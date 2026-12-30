"""Compares what the server of a galaxy writes with what its client reads, and what either side
sends with what it receives."""

from .wiretype import MISMATCH, NOTE, SAME, compare_names, compare_sequences, show_names, strip, trace

# The client names three members after their role; its comments give the server's names.
CLIENT_ALIASES = {
    "m_attributes": "m_totalAttributes",
    "m_maxAttributes": "m_totalMaxAttributes",
    "m_unmodifiedMaxAttributes": "m_maxAttributes",
}
# Constructors that send less than the message has, on purpose, by message:
# each entry is `(sent_members, exact_received_members)`.
SHORT_FORMS = {
    # A client that has no GUID leaves out only the final `guid` member.
    "LoginClientId": ((("id", "key", "version"), ("id", "key", "version", "guid")),),
}


def disagreements(profile):
    """Every mismatch within a galaxy: those on record, and those the layouts show now."""
    if not profile["client"]:
        return constructors(profile)[0]
    recorded = (profile["server_client_parity"] or {}).get("mismatches", [])
    found = parity(profile)["mismatches"]
    return found + [entry for entry in recorded if entry not in found]


def describe(entry):
    """What the two sides of a mismatch have."""
    return ("receives %(receives)s, sends %(sends)s" if "sends" in entry
            else "server %(server)s, client %(client)s") % entry


def constructors(profile):
    """Messages that a constructor sends in another form than the receiving constructor of the same
    side reads, as `(mismatches, notes)`.

    Server and client share these classes, so a side that disagrees with itself also disagrees with
    the other one, although their receiving constructors match.
    """
    mismatches, notes = [], []
    for side, layout in (("server", profile), ("client", profile["client"])):
        for name, message in layout["messages"].items() if layout else ():
            where = "%s messages.%s" % (side, name)
            receives, sends, expected = message["fields"], [], list(SHORT_FORMS.get(name, ()))
            received_names = tuple(field["name"] for field in receives)
            for variant in message.get("constructor_variants", ()):
                members = tuple(field["name"] for field in variant)
                pair = (members, received_names)
                if pair in expected and variant == receives[:len(variant)]:
                    expected.remove(pair)
                    notes.append("%s: may be sent as %s" % (where, ", ".join(members)))
                else:
                    sends.append(show_fields(variant))
            if sends:
                mismatches.append({"where": where, "problem": "constructors disagree",
                                   "receives": show_fields(receives), "sends": " or ".join(sends)})
    return mismatches, notes


def show_fields(fields):
    return "(%s)" % ", ".join("%(name)s: %(wire_type)s" % field for field in fields)


def parity(profile):
    """The number of fields on each side, the mismatches, and the differences that do no harm."""
    client = profile["client"]
    mismatches, notes = [], []

    def record(where, problem, server, client_side):
        mismatches.append({"where": where, "problem": problem, "server": server, "client": client_side})

    for key in ("network_version_id", "attributes_count"):
        if profile[key] != client[key]:
            record(key, "unresolved" if None in (profile[key], client[key]) else "value",
                   profile[key], client[key])
    for name, value in profile["controller_messages"].items():
        if client["controller_messages"].get(name) != value:
            record("controller_messages." + name, "value", value, client["controller_messages"].get(name))
    counts = {}
    for name, sides in profile["baselines"].items():
        counts[name] = {side: len(fields) for side, fields in sides.items()}
        _compare_fields(name, sides["server"], sides["client"], profile["structs"], client["structs"],
                        CLIENT_ALIASES if name == "CREO6" else {}, record, notes)
    for name, message in profile["messages"].items():
        _compare_fields("messages." + name, message["fields"], client["messages"][name]["fields"],
                        profile["structs"], client["structs"], {}, record, notes)
    inconsistent, short_forms = constructors(profile)
    mismatches += inconsistent
    notes += short_forms
    return {"status": "mismatch" if mismatches else "match", "field_counts": counts,
            "mismatches": mismatches, "notes": notes}


def _compare_fields(where, server, client, server_structs, client_structs, aliases, record, notes):
    if len(server) != len(client):
        record(where, "field count", len(server), len(client))
    server_names = [field["name"] for field in server]
    client_names = [aliases.get(field["name"], field["name"]) for field in client]
    if len(server) != len(client):
        for name in server_names:
            if name not in client_names:
                record("%s.%s" % (where, name), "missing on client", name, None)
        for name in client_names:
            if name not in server_names:
                record("%s.%s" % (where, name), "missing on server", None, name)
    for index, (left, right) in enumerate(zip(server, client)):
        place = "%s[%d]" % (where, index)
        name, other = left["name"], client_names[index]
        if name != other:
            if name in client_names or other in server_names:
                record(place, "order", name, other)
                continue
            notes.append("%s: server %s is client %s" % (place, name, right["name"]))
        if "unresolved" in (left["wire_type"], right["wire_type"]):
            record("%s.%s" % (place, name), "unresolved", left["wire_type"], right["wire_type"])
            continue
        ours = trace(left["wire_type"], server_structs)
        theirs = trace(right["wire_type"], client_structs)
        result = compare_sequences(strip(ours), strip(theirs))
        names = SAME if result == MISMATCH else compare_names(ours, theirs)
        if result == MISMATCH:
            record("%s.%s" % (place, name), "type", left["resolved_type"], right["resolved_type"])
        elif names == MISMATCH:
            record("%s.%s" % (place, name), "member order", show_names(ours), show_names(theirs))
        elif names == NOTE:
            notes.append("%s.%s: server members %s are client %s"
                         % (place, name, show_names(ours), show_names(theirs)))
        if result == NOTE:
            notes.append("%s.%s: same width, server %s, client %s"
                         % (place, name, left["resolved_type"], right["resolved_type"]))
