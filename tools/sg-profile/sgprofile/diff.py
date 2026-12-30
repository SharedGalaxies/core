"""Classifies the differences between two Galaxy Profiles by what they cost."""

from .parity import describe, disagreements, show_fields
from .wiretype import MISMATCH, NOTE, SAME, compare_names, compare_sequences, show, show_names, strip, trace

NO_IMPACT = "NO_IMPACT"
# Code that is built with the server picks the change up. Hand-written Edge codecs need an edit.
RECOMPILE = "RECOMPILE"
# Adapter code relies on it, native or not.
SHIM_CHANGE = "SHIM_CHANGE"
# Game data a Shared Space needs is missing.
CONTENT_GAP = "CONTENT_GAP"
IMPACTS = (SHIM_CHANGE, RECOMPILE, CONTENT_GAP, NO_IMPACT)
BREAKING = (SHIM_CHANGE, RECOMPILE, CONTENT_GAP)

# Both ends of a session must agree on these two. The rest only tune one end.
SESSION_DEFAULTS = ("crcBytes", "maxRawPacketSize")


def diff(before, after):
    """Returns `{impact, where, change, before, after}` for each difference, worst first."""
    found = _Differences()
    _protocol(found, _side(before, "server"), _side(after, "server"))
    if before["client"] and after["client"]:
        client = _Differences()
        _protocol(client, _side(before, "client"), _side(after, "client"))
        for entry in client.entries:
            if entry not in found.entries:  # Most changes are made to both sides.
                found.entries.append(dict(entry, where="client " + entry["where"]))
    _parity(found, before, after)
    _slots(found, before["slots"], after["slots"])
    _templates(found, before["templates"], after["templates"])
    _movement(found, before["creature_movement"], after["creature_movement"])
    return sorted(found.entries, key=lambda entry: IMPACTS.index(entry["impact"]))


def is_breaking(differences):
    return any(entry["impact"] in BREAKING for entry in differences)


class _Differences:
    def __init__(self):
        self.entries = []

    def add(self, impact, where, change, before, after):
        self.entries.append({"impact": impact, "where": where, "change": change,
                             "before": before, "after": after})


def _side(profile, side):
    """What one side of a galaxy implements, in the form a profile has for the server."""
    view = dict(profile if side == "server" else profile["client"])
    view["baselines"] = {name: sides[side] for name, sides in profile["baselines"].items()}
    return view


def _protocol(found, before, after):
    if before["network_version_id"] != after["network_version_id"]:
        found.add(SHIM_CHANGE, "network_version_id", "changed",
                  before["network_version_id"], after["network_version_id"])
    if before["attributes_count"] != after["attributes_count"]:
        found.add(RECOMPILE, "attributes_count", "changed",
                  before["attributes_count"], after["attributes_count"])
    _baselines(found, before, after)
    _messages(found, before, after)
    _values(found, "controller_messages", before["controller_messages"], after["controller_messages"],
            lambda name: SHIM_CHANGE)
    _values(found, "network_defaults", before["network_defaults"], after["network_defaults"],
            lambda name: RECOMPILE if name in SESSION_DEFAULTS else NO_IMPACT)


def _parity(found, before, after):
    """A galaxy that disagrees with itself has no single layout an adapter could be proven for."""
    old, new = ({(entry["where"], entry["problem"], "sends" in entry): describe(entry)
                 for entry in disagreements(profile)} for profile in (before, after))
    for key in sorted(set(old) | set(new)):
        where, problem, one_sided = key
        if one_sided:
            found.add(SHIM_CHANGE, where, problem, old.get(key), new.get(key))
        else:
            found.add(RECOMPILE, "client_parity." + where, "server and client disagree (%s)" % problem,
                      old.get(key), new.get(key))


def _baselines(found, before, after):
    # A field added to or removed from one package may have moved to another package of the object.
    added, removed = {}, {}
    for name in sorted(set(before["baselines"]) | set(after["baselines"])):
        if name not in after["baselines"] or name not in before["baselines"]:
            present = name in before["baselines"]
            found.add(RECOMPILE, name, "package removed" if present else "package added",
                      name if present else None, None if present else name)
            continue
        old = before["baselines"][name]
        new = after["baselines"][name]
        gone, fresh = _fields(found, RECOMPILE, name, old, new, before["structs"], after["structs"])
        for index, field in gone:
            removed[(name[:-1], field["name"])] = (name, index, field)
        for index, field in fresh:
            added[(name[:-1], field["name"])] = (name, index, field)
    for key in sorted(set(removed) | set(added)):
        old, new = removed.get(key), added.get(key)
        if old and new:
            change = "field moved to another package"
        else:
            change = "field removed" if old else "field added"
        package, _, field = old or new
        found.add(RECOMPILE, "%s.%s" % (package, field["name"]), change, _place(old), _place(new))


def _place(entry):
    return "%s[%d] %s" % (entry[0], entry[1], entry[2]["resolved_type"]) if entry else None


def _messages(found, before, after):
    for name in sorted(set(before["messages"]) | set(after["messages"])):
        old, new = before["messages"].get(name), after["messages"].get(name)
        if old is None or new is None:
            found.add(SHIM_CHANGE, name, "message removed" if old else "message added",
                      name if old else None, name if new else None)
            continue
        gone, fresh = _fields(found, SHIM_CHANGE, name, old["fields"], new["fields"],
                              before["structs"], after["structs"])
        for index, field in gone:
            found.add(SHIM_CHANGE, "%s.%s" % (name, field["name"]), "field removed",
                      _place((name, index, field)), None)
        for index, field in fresh:
            found.add(SHIM_CHANGE, "%s.%s" % (name, field["name"]), "field added",
                      None, _place((name, index, field)))
        sent, sends = _variants(old, before["structs"]), _variants(new, after["structs"])
        if [layout for layout, _ in sent] != [layout for layout, _ in sends]:
            found.add(SHIM_CHANGE, name, "sending constructors changed",
                      " or ".join(shown for _, shown in sent) or None,
                      " or ".join(shown for _, shown in sends) or None)


def _variants(message, structs):
    """What constructors send other than what the message reads: members with their layouts, and text."""
    return [([(field["name"], _expanded(field, structs)) for field in variant], show_fields(variant))
            for variant in message.get("constructor_variants", ())]


def _fields(found, impact, where, old, new, old_structs, new_structs):
    """Reports changed and reordered fields. Returns those only one side has, by index."""
    names, others = [f["name"] for f in old], [f["name"] for f in new]
    gone = {i: f for i, f in enumerate(old) if f["name"] not in others}
    fresh = {i: f for i, f in enumerate(new) if f["name"] not in names}
    if len(old) == len(new):
        for index in sorted(set(gone) & set(fresh)):
            left, right = gone[index], fresh[index]
            layout, members = _compare(left, right, old_structs, new_structs)
            if layout == SAME and members != MISMATCH:
                found.add(NO_IMPACT, "%s[%d]" % (where, index), "field renamed", left["name"], right["name"])
                del gone[index], fresh[index]
    kept = [name for name in names if name in others]
    order = [name for name in others if name in names]
    if kept != order:
        found.add(impact, where, "fields reordered", kept, order)
    after = {field["name"]: field for field in new}
    for field in old:
        other = after.get(field["name"])
        if other is None:
            continue
        place = "%s.%s" % (where, field["name"])
        result, members = _compare(field, other, old_structs, new_structs)
        if result == MISMATCH or field["container"] != other["container"]:
            left, right = field["resolved_type"], other["resolved_type"]
            if left == right:
                found.add(impact, place, "layout of its struct changed",
                          _expanded(field, old_structs), _expanded(other, new_structs))
            else:
                found.add(impact, place, "type changed", left, right)
        elif members == MISMATCH:
            found.add(impact, place, "members of its struct reordered",
                      show_names(_leaves(field, old_structs)), show_names(_leaves(other, new_structs)))
        elif result == NOTE:
            found.add(impact, place, "signedness changed",
                      field["resolved_type"], other["resolved_type"])
        elif field["resolved_type"] != other["resolved_type"]:
            found.add(NO_IMPACT, place, "same layout, other C++ type",
                      field["resolved_type"], other["resolved_type"])
        elif members == NOTE:
            found.add(NO_IMPACT, place, "members of its struct renamed",
                      show_names(_leaves(field, old_structs)), show_names(_leaves(other, new_structs)))
    return sorted(gone.items()), sorted(fresh.items())


def _compare(left, right, left_structs, right_structs):
    """How the layouts of two fields compare, and how the names within them do if the layouts match."""
    ours, theirs = _leaves(left, left_structs), _leaves(right, right_structs)
    layout = compare_sequences(strip(ours), strip(theirs))
    return layout, SAME if layout == MISMATCH else compare_names(ours, theirs)


def _leaves(field, structs):
    return trace(field["wire_type"], structs)


def _expanded(field, structs):
    return ", ".join(map(show, strip(_leaves(field, structs))))


def _values(found, where, old, new, impact):
    for name in sorted(set(old) | set(new)):
        if old.get(name) != new.get(name):
            found.add(impact(name), "%s.%s" % (where, name), "changed", old.get(name), new.get(name))


def _slots(found, old, new):
    if old is None or new is None:
        if old is not new:
            found.add(CONTENT_GAP if new is None else NO_IMPACT, "slots",
                      "only one profile has game data", bool(old), bool(new))
        return
    if old["anything_slot_count"] != new["anything_slot_count"]:
        found.add(SHIM_CHANGE, "slots.anything_slot_count", "every arrangement index shifts",
                  old["anything_slot_count"], new["anything_slot_count"])
    _names(found, "slots", old["slot_names"], new["slot_names"])
    before, after = old["arrangements"], new["arrangements"]
    _names(found, "arrangements", before, after)
    for name in sorted(set(before) & set(after)):
        left = [option["slots"] for option in before[name]]
        right = [option["slots"] for option in after[name]]
        if left != right:
            found.add(SHIM_CHANGE, "arrangements." + name, "changed", left, right)


def _templates(found, old, new):
    if old is not None and new is not None:
        _names(found, "templates", old, new)


def _names(found, where, old, new):
    for name in sorted(set(old) - set(new)):
        found.add(CONTENT_GAP, "%s.%s" % (where, name), "missing", name, None)
    for name in sorted(set(new) - set(old)):
        found.add(NO_IMPACT, "%s.%s" % (where, name), "added", None, name)


def _movement(found, old, new):
    # The Edge writes these constants into CREO 4 itself. A native server reads its own template.
    _values(found, "creature_movement", old or {}, new or {}, lambda name: RECOMPILE)
