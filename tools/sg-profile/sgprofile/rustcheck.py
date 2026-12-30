"""Compares the hand-written codecs of the Edge adapters with a Galaxy Profile."""

import math
import os
import re

from . import ProfileError
from .cpp import Unresolved, matching, split_top_level, strip_comments
from .extract import PLAYER_OBJECT
from .parity import describe, disagreements
from .wiretype import (MISMATCH, Leaf, canonical, compare_atoms, displaced, show, show_names, strip, trace,
                       under)

RESTORATION = os.path.join("crates", "sg-adapter-restoration", "src")
SWG_SOURCE = os.path.join("crates", "sg-adapter-swg-source", "src")
COMMON = os.path.join("crates", "sg-adapter-common", "src")

OBJECT_TAGS = {"BUILDING": "BUIO", "CREATURE": "CREO", "PLAYER": "PLAY", "CELL": "SCLT", "TANGIBLE": "TANO",
               "WEAPON": "WEAO", "SHIP": "SHIP"}
SCALARS = {"bool": "bool", "u8": "u8", "i8": "i8", "u16": "u16", "i16": "i16", "u32": "u32",
           "i32": "i32", "u64": "u64", "i64": "i64", "f32": "f32", "String": "string", "Unicode": "unicode"}
CONTROLLER_IDS = {
    "DATA_TRANSFORM": "CM_netUpdateTransform",
    "DATA_TRANSFORM_WITH_PARENT": "CM_netUpdateTransformWithParent",
    "SPATIAL_CHAT_SEND": "CM_spatialChatSend",
    "SPATIAL_CHAT_RECEIVE": "CM_spatialChatReceive",
    "COMMAND_QUEUE_ENQUEUE": "CM_commandQueueEnqueue",
    "COMMAND_QUEUE_REMOVE": "CM_commandQueueRemove",
    "SOCIAL_RECEIVE": "CM_socialReceive",
    "SOCIAL_SEND": "CM_socialSend",
    "SET_POSTURE": "CM_setPosture",
    "TELEPORT_ACK": "CM_teleportAck",
}
# Two values of the same width can trade places without a trace in the types, so every C++ member must
# have the name of its Rust field, apart from case, underscores and a `m_` or `get` prefix. These are
# the members the codecs rename on purpose, by the struct, message or, for `baselines`, package that
# declares them. A dot reaches into a Rust struct, and an empty name stands for a C++ struct whose
# members the codec declares itself.
RUST_NAMES = {
    "baselines": {
        "m_accountNumLotsOverLimitSpam": "lots_over_limit_spam",
        "m_alternateAppearanceSharedObjectTemplateName": "alternate_appearance",
        "m_attribBonus": "attribute_bonus",
        "m_attribWounds": "attribute_wounds",
        "m_cellLabel": "label",
        "m_currentGcwRank": "gcw_rank",
        "m_currentGcwRankProgress": "gcw_rank_progress",
        "m_descriptionStringId": "description_id",
        "m_effectsMap": "effects",
        "m_expModified": "experience_modified",
        "m_experiencePoints": "experience",
        "m_friendList": "friends",
        "m_gcwRatingActualCalcTime": "gcw_rating_calc_time",
        "m_groupMissionCriticalObjectSet": "group_mission_critical_objects",
        "m_ignoreList": "ignored",
        "m_labelLocationOffset": "label_offset",
        "m_masterId": "master",
        "m_matchMakingCharacterProfileId": "character_profile",
        "m_matchMakingPersonalProfileId": "personal_profile",
        "m_modMap": "skill_mods",
        "m_nameStringId": "name_id",
        "m_objectName": "name",
        "m_passiveRevealPlayerCharacter": "passive_reveal",
        "m_petCommandList": "pet_commands",
        "m_petId": "pet",
        "m_privledgedTitle": "privileged_title",
        "m_roleIconChoice": "role_icon",
        "m_scaleFactor": "scale",
        "m_wearableAppearanceData": "appearance_wearables",
        "m_wearableData": "wearables",
        # Only the client has these.
        "m_gcwRatingActualCalcTimeServerEpoch": "gcw_rating_calc_time",
        "m_pvpFactionId": "pvp_faction",
        "m_serverPosture": "posture",
        "m_squelchExpireTimeServerEpoch": "squelch_expire_time",
    },
    "BaselinesMessage": {"target": "oid", "typeId": "object_type"},
    "BitArray": {"m_numInUseBytes": "bytes.len", "m_numInUseBits": "bits", "m_arrayData": "bytes"},
    "CmdStartScene": {"objectId": "player_oid", "templateName": "player_template"},
    "DeltasMessage": {"target": "oid", "typeId": "object_type"},
    "ErrorMessage": {"errorName": "name"},
    "MatchMakingId": {"ints": ""},
    "ObjControllerMessage": {"networkId": "oid"},
    "SceneCreateObjectByCrc": {"m_networkId": "oid", "m_transform": ""},
    "SceneDestroyObject": {"m_networkId": "oid"},
    "SceneEndBaselines": {"networkId": "oid"},
    "SelectCharacter": {"m_id": "character_oid"},
    "StringId": {"getTextIndex": "index"},
    "SuiCommand": {"m_type": "kind", "m_parametersWide": "wide", "m_parametersNarrow": "narrow"},
    "SuiCreatePageMessage": {"m_pageData": ""},
    "SuiEventNotification": {"m_subscribedEventIndex": "event_index",
                             "m_subscribedProperties": "properties"},
    "SuiForceClosePage": {"m_clientPageId": "page_id"},
    "SuiPageData": {"m_associatedObjectId": "associated_object", "m_maxRangeFromObject": "max_range"},
    "Transform": {"q": "rotation", "v": "position"},
    "UpdateContainmentMessage": {"m_networkId": "oid", "m_containerId": "container",
                                 "m_slotArrangement": "arrangement"},
    "UpdateTransformMessage": {"m_networkId": "oid", "m_positionX": "pos.x", "m_positionY": "pos.y",
                               "m_positionZ": "pos.z", "m_sequenceNumber": "sequence"},
    "UpdateTransformWithParentMessage": {
        "m_cellId": "cell_oid", "m_networkId": "oid", "m_positionX": "pos.x", "m_positionY": "pos.y",
        "m_positionZ": "pos.z", "m_sequenceNumber": "sequence"},
    # The codec writes whether there is a weapon, and its baselines only then.
    "WearableEntry": {"m_appearanceString": "appearance", "m_networkId": "oid",
                      "m_objectTemplate": "template_crc", "isWeapon": "weapon"},
}
# The codecs follow the client's names of these. On the server, `m_maxAttributes` is another field.
SERVER_NAMES = {
    "m_totalAttributes": "attributes",
    "m_totalMaxAttributes": "max_attributes",
    "m_maxAttributes": "unmodified_max_attributes",
}
# Arrangements the adapters put objects into, by a slot each: the ghost of every character, and the
# classic wearables. They all are the first of their template.
REQUIRED_ARRANGEMENTS = {
    PLAYER_OBJECT: "ghost",
    "wearables/shirt": "chest1",
    "wearables/pants": "pants1",
    "wearables/shoe": "shoes",
    "wearables/jacket_longsleeve": "chest2",
    "wearables/robe_longsleeve": "chest2",
}
# Constants that stand for another arrangement than the first, by the arrangement file and slot they name.
OTHER_ARRANGEMENTS = {"PILOT_ARRANGEMENT": ("player", "ship_pilot")}
# What the elements of an array type stand for.
COMPONENTS = {"Vec3": ("x", "y", "z")}

# Severity of a finding. A mismatch breaks the client; a warning only degrades what it shows.
MISMATCHED, WARNING, INFO = "MISMATCH", "WARNING", "INFO"


class RustSource:
    """The structs, packages, messages and constants that some Rust files declare."""

    def __init__(self):
        self.files = {}
        self.structs = {}    # name: [(field, type)], base fields first
        self.puts = {}       # name: body of a hand-written `Archive::put`
        self.aliases = {}
        self.packages = {}   # "CREO3": struct name
        self.messages = {}   # message name: (struct name, MEMBERS expression)
        self.constants = {}  # name: (value, file, line)

    def read(self, root, path):
        with open(os.path.join(root, path), encoding="utf-8") as source:
            text = strip_rust(source.read())
        self.files[path] = text
        for match in re.finditer(r"\bpub (?:\([^)]*\) )?type (\w+) = ((?:\[[^\]]*\]|[^;\[])+);", text):
            self.aliases[match.group(1)] = match.group(2)
        for match in re.finditer(r"\bconst (\w+): ([^=;]+?) = ([^;]+);", text):
            line = text.count("\n", 0, match.start()) + 1
            self.constants.setdefault(match.group(1), (match.group(3).strip(), path, line))
        macros = [(m.start(), matching(text, m.end() - 1))
                  for m in re.finditer(r"\bmacro_rules!\s*\w+\s*\{", text)]

        def generated(at):
            return any(start < at < end for start, end in macros)

        for match in re.finditer(r"\bstruct (\w+)(?:<[^>]*>)?\s*([{(;])", text):
            if generated(match.start()):
                continue
            opening = match.end() - 1
            body = "" if match.group(2) == ";" else text[match.end():matching(text, opening)]
            if match.group(2) == "(":
                self.structs[match.group(1)] = [
                    (str(i), re.sub(r"^\s*pub(\([^)]*\))?\s+", "", part).strip())
                    for i, part in enumerate(split_top_level(body)) if part.strip()]
            else:
                self.structs[match.group(1)] = _fields(body)
        for match in re.finditer(r"\bbaseline_packages!\s*\{", text):
            if not generated(match.start()):
                self._packages(text[match.end():matching(text, match.end() - 1)], path)
        for match in re.finditer(r"\bgame_messages!\s*\{", text):
            body = text[match.end():matching(text, match.end() - 1)]
            for name, message in re.findall(r"(\w+)\s*=\s*\"(\w+)\"", body):
                self.messages[message] = (name, "Self::OWN_FIELDS")
        for match in re.finditer(r"\bimpl (?:[\w:$]+::)?GameWire for (\w+)\s*\{", text):
            self._message(match.group(1), text[match.end():matching(text, match.end() - 1)], path)
        for match in re.finditer(r"\bimpl Archive for (\w+)\s*\{", text):
            body = text[match.end():matching(text, match.end() - 1)]
            put = re.search(r"\bfn put\([^)]*\)\s*\{", body)
            if put:
                self.puts[match.group(1)] = body[put.end():matching(body, put.end() - 1)]

    def _packages(self, body, path):
        found = 0
        for match in re.finditer(r"\b(\w+)\((\w+), (\d+)\)\s*extends\s+(\w+)\s*\{", body):
            name, kind, number, base = match.groups()
            if kind not in OBJECT_TAGS:
                raise ProfileError("%s: unknown object type %s" % (path, kind))
            fields = _fields(body[match.end():matching(body, match.end() - 1)])
            self.structs[name] = [("base", base)] + fields
            self.packages[OBJECT_TAGS[kind] + number] = name
            found += 1
        if found != len(re.findall(r"\bextends\b", body)):
            raise ProfileError("%s: cannot read every baseline package" % path)

    def _message(self, name, body, path):
        text = re.search(r"\bNAME\s*:[^=]*=\s*(?:\"(\w+)\"|(\w+)::NAME)\s*;", body)
        members = re.search(r"\bMEMBERS\s*:\s*u16\s*=\s*([^;]+);", body)
        if not text or not members:
            raise ProfileError("%s: cannot read the message name or MEMBERS of %s" % (path, name))
        message = text.group(1) or next(
            (known for known, (struct, _) in self.messages.items() if struct == text.group(2)), text.group(2))
        self.messages[message] = (name, members.group(1).strip())

    # -- layouts

    def fields(self, name):
        """Synchronized fields of a package, inherited ones first."""
        name = self._resolve(name)
        if name not in self.structs:
            raise Unresolved("no Rust struct %s" % name)
        found = []
        for field, kind in self.structs[name]:
            found += self.fields(kind) if field == "base" else [(field, kind)]
        return found

    def _resolve(self, name):
        while name in self.aliases and re.match(r"^\w+$", self.aliases[name]):
            name = self.aliases[name]
        return name

    def atoms(self, kind):
        """The values a Rust type writes, in the terms of `wiretype.flatten`."""
        return strip(self.leaves(kind))

    def leaves(self, kind):
        """The values a Rust type writes, with the fields they belong to, like `wiretype.trace`."""
        kind = kind.strip()
        if kind in SCALARS:
            return [Leaf((), SCALARS[kind])]
        if kind.startswith("("):
            return self._elements([part for part in split_top_level(kind[1:-1]) if part.strip()])
        array = re.match(r"^\[(.+);\s*(\d+)\]$", kind)
        if array:
            return self._elements([array.group(1)] * int(array.group(2)))
        generic = re.match(r"^(\w+)<(.*)>$", kind, re.S)
        if generic:
            wrapper = {"Vec": "counted", "DeltaVec": "delta", "DeltaMap": "delta_map"}.get(generic.group(1))
            if wrapper is None:
                raise Unresolved("unknown Rust container %s" % kind)
            parts = split_top_level(generic.group(2))
            element = self._elements(parts) if len(parts) > 1 else self.leaves(parts[0])
            return [Leaf((), (wrapper, tuple(element)))]
        if kind == "EmptyContainer":
            return [Leaf((), ("delta_any", ()))]
        if kind in self.aliases:
            found = self.leaves(self.aliases[kind])
            names = COMPONENTS.get(kind)
            if names and [leaf.path for leaf in found] == [((None, str(i)),) for i in range(len(names))]:
                return [Leaf(((kind, name),), leaf.atom) for name, leaf in zip(names, found)]
            return found
        if kind in self.structs:
            found = self.written(kind)
            if [field for field, _ in self.structs[kind]] == ["0"]:
                return [Leaf(leaf.path[1:], leaf.atom) for leaf in found]  # A newtype adds no name.
            return found
        raise Unresolved("unknown Rust type %s" % kind)

    def _elements(self, kinds):
        return [leaf for index, kind in enumerate(kinds) for leaf in under(None, str(index), self.leaves(kind))]

    def written(self, name):
        """Every value a struct writes. The path of each leaf starts with the field it belongs to."""
        name = self._resolve(name)
        if name not in self.structs:
            raise Unresolved("no Rust struct %s" % name)
        types = dict(self.structs[name])
        if name not in self.puts:
            return [leaf for field, kind in self.structs[name]
                    for leaf in under(name, field, self.leaves(kind))]
        found = []
        loops = re.sub(r"\bfor (\w+) in \[([^\]]*)\]\s*\{\s*\1\.put\(writer\);\s*\}",
                       lambda m: "".join("%s.put(writer);" % part.strip()
                                         for part in m.group(2).split(",") if part.strip()), self.puts[name])
        # What follows a flag is written only if it is set, and left out here as in `_written`.
        loops = re.sub(r"\bfor (\w+) in self\.(\w+)\.iter\(\)\.flat_map\([^{}]*\)\s*\{([^{}]*)\}",
                       lambda m: "" if types.get(m.group(2), "").startswith("Option<")
                       and "%s.put(writer);" % m.group(1) in m.group(3) else m.group(0), loops)
        for statement in filter(None, (part.strip() for part in loops.split(";"))):
            field = re.match(r"^self\.(\w+)\.put\(writer\)$", statement)
            literal = re.match(r"^(true|false|\d[\d_]*_([ui]\d+))\.put\(writer\)$", statement)
            raw = re.match(r"^writer\.raw\(&self\.(\w+)\)$", statement)
            count = re.match(r"^writer\.count\(self\.(\w+)\.len\(\)\)$", statement)
            flag = re.match(r"^self\.(\w+)\.is_some\(\)\.put\(writer\)$", statement)
            if field and field.group(1) in types:
                if types[field.group(1)] == "ControllerData":
                    continue  # Follows the members of its message, and depends on the opcode.
                found += under(name, field.group(1), self.leaves(types[field.group(1)]))
            elif literal:
                found.append(Leaf(((name, literal.group(1)),), literal.group(2) or "bool"))
            elif raw:
                found.append(Leaf(((name, raw.group(1)),), ("array", (Leaf((), "u8"),))))
            elif count:
                found.append(Leaf(((name, count.group(1)), (name, "len")), "u32"))
            elif flag and types.get(flag.group(1), "").startswith("Option<"):
                found.append(Leaf(((name, flag.group(1)),), "bool"))
            elif statement == "self.data.id().put(writer)":
                found.append(Leaf(((name, "message"),), "u32"))
            else:
                raise Unresolved("cannot read `%s` in Archive::put for %s" % (statement, name))
        return found

    def members(self, name, expression):
        """Evaluates `MEMBERS`, such as `Self::OWN_FIELDS + 2`."""
        match = re.match(r"^(?:(Self::OWN_FIELDS)|(\d+))(?:\s*([+-])\s*(\d+))?$", expression)
        if not match:
            raise Unresolved("cannot evaluate MEMBERS of %s: %s" % (name, expression))
        value = len(self.structs[name]) if match.group(1) else int(match.group(2))
        return value + int((match.group(3) or "+") + (match.group(4) or "0"))

    def number(self, name):
        """The value of a numeric constant, also of one that adds to another, or `None`."""
        value = self.constants.get(name, ("",))[0]
        total = re.match(r"^([A-Z]\w*) \+ (\d+)$", value)
        if total and total.group(1) != name:
            base = self.number(total.group(1))
            return None if base is None else base + int(total.group(2))
        value = value.replace("_", "")
        return int(value, 0) if re.match(r"^-?(0x[0-9a-fA-F]+|\d+)$", value) else None


def strip_rust(text):
    """Drops comments, attributes and test modules. Line numbers stay the same."""
    # A lifetime is not the start of a character literal.
    text = re.sub(r"'(?=(?:static|_|[a-z])\b(?!'))", " ", text)
    text = strip_comments(text)
    for match in reversed(list(re.finditer(r"#\[cfg\(test\)\]\s*mod \w+\s*\{", text))):
        end = matching(text, match.end() - 1) + 1
        text = text[:match.start()] + "\n" * text.count("\n", match.start(), end) + text[end:]
    return re.sub(r"#!?\[[^\]]*\]", "", text)


def _fields(body):
    found = []
    for part in split_top_level(body):
        if not part.strip():
            continue
        match = re.match(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(\w+)\s*:\s*(.+?)\s*$", part, re.S)
        if not match:
            raise ProfileError("cannot read the Rust field `%s`" % part.strip())
        found.append((match.group(1), match.group(2)))
    return found


# -- the check


def check_rust(profile, core_dir, dialect="auto"):
    """Returns `(dialect, findings, checked)`, findings as `{severity, where, problem, ...}`."""
    dialects = {"restoration": _load(core_dir, False), "swg-source": _load(core_dir, True)}
    versions = {name: _version(source, name) for name, source in dialects.items()}
    if dialect == "auto":
        dialect = next((name for name, version in versions.items()
                        if version == profile["network_version_id"]), None)
        if dialect is None:
            raise ProfileError("no dialect declares network version %s; choose one with --dialect"
                               % profile["network_version_id"])
    check = _Check(profile, dialects[dialect], dialect)
    check.run(versions[dialect])
    return dialect, check.findings, check.checked


def _load(core_dir, swg_source):
    source = RustSource()
    wire = os.path.join(RESTORATION, "wire")
    if not os.path.isdir(os.path.join(core_dir, wire)):
        raise ProfileError("no %s under %s" % (wire, core_dir))
    paths = [os.path.join(wire, name) for name in sorted(os.listdir(os.path.join(core_dir, wire)))
             if name.endswith(".rs")]
    paths += [os.path.join(COMMON, "soe_udp.rs"), os.path.join(RESTORATION, "edge", "scene.rs")]
    if not swg_source:
        paths.append(os.path.join(RESTORATION, "dialect.rs"))
    for path in paths:
        source.read(core_dir, path)
    if swg_source:
        # The dialect replaces some packages and constants, and inherits the rest.
        override = os.path.join(SWG_SOURCE, "dialect.rs")
        inherited, source.constants = source.constants, {}
        source.read(core_dir, override)
        source.constants = dict(inherited, **source.constants)
    return source


def _version(source, dialect):
    text = source.constants.get("NETWORK_VERSION_ID", ("",))[0]
    # A trait implementation repeats the constant under the same name.
    if not re.match(r'^"[^"]+"$', text):
        raise ProfileError("the %s dialect declares no NETWORK_VERSION_ID" % dialect)
    return text.strip('"')


def _plain(name):
    return re.sub(r"[._]", "", name).lower()


def _expected_name(path, side):
    """The name a codec must give to a value the C++ sources call `path`."""
    found = []
    for owner, member in path:
        name = SERVER_NAMES.get(member) if owner == "baselines" and side == "server" else None
        if name is None:
            name = RUST_NAMES.get(owner, {}).get(member)
        found.append(canonical(member) if name is None else _plain(name))
    return "".join(found)


def _rust_name(path):
    return _plain("".join(member for _, member in path))


class _Check:
    def __init__(self, profile, rust, dialect):
        self.profile, self.rust, self.dialect = profile, rust, dialect
        self.findings = []
        self.checked = {"packages": 0, "fields": 0, "messages": 0, "constants": 0}
        self.side, self.structs = "server", profile["structs"]
        self.reported = set()

    def add(self, severity, where, problem, expected=None, got=None, file=None, line=None):
        entry = {"severity": severity, "where": where, "problem": problem,
                 "profile": expected, "rust": got}
        if file:
            entry["file"], entry["line"] = file, line
        self.findings.append(entry)

    def differs(self, key, severity, where, *details):
        """Reports a difference to one side's layout, unless the other side has the same one."""
        if key not in self.reported:
            self.reported.add(key)
            self.add(severity, where if self.side == "server" else "client " + where, *details)

    def count(self, what):
        self.checked[what] += self.side == "server"

    def run(self, version):
        self.constant("network_version_id", self.profile["network_version_id"], version, "NETWORK_VERSION_ID")
        self.number("attributes_count", self.profile["attributes_count"], "NUMBER_OF_ATTRIBUTES")
        defaults = self.profile["network_defaults"]
        self.number("network_defaults.crcBytes", defaults["crcBytes"], "DEFAULT_CRC_BYTES")
        self.number("network_defaults.maxRawPacketSize", defaults["maxRawPacketSize"],
                    "DEFAULT_MAX_PACKET_SIZE")
        for name, message in CONTROLLER_IDS.items():
            self.number("controller_messages." + message,
                        self.profile["controller_messages"].get(message), name)
        for name in sorted(set(self.rust.packages) - set(self.profile["baselines"])):
            self.add(INFO, name, "not in the profile", None, self.rust.packages[name])
        missing = [name for name in self.profile["messages"] if name not in self.rust.messages]
        if missing:
            self.add(INFO, "messages", "no Rust codec", ", ".join(missing))
        self.layouts(self.profile["messages"])
        client = self.profile["client"]
        if client:
            self.side, self.structs = "client", client["structs"]
            self.layouts(client["messages"])
        else:
            self.add(INFO, "client", "not checked: the profile has no client sources")
        for entry in disagreements(self.profile):
            if "sends" in entry:
                self.add(MISMATCHED, entry["where"], "%s, %s" % (entry["problem"], describe(entry)))
            else:
                self.add(MISMATCHED, "client_parity." + entry["where"],
                         "server and client disagree (%s), %s" % (entry["problem"], describe(entry)))
        self.arrangements()
        self.movement()

    # -- constants

    def number(self, where, expected, name):
        self.constant(where, expected, self.rust.number(name), name)

    def constant(self, where, expected, got, name):
        self.checked["constants"] += 1
        if got is None:
            self.add(MISMATCHED, where, "no Rust constant %s" % name, expected)
        elif expected != got:
            _, file, line = self.rust.constants.get(name, (None, None, None))
            self.add(MISMATCHED, where, "value of %s" % name, expected, got, file, line)

    def locate(self, struct, field=None):
        """Where a struct, or one of its fields, is declared."""
        struct = self.rust._resolve(struct)
        for file, text in self.rust.files.items():
            for pattern in (r"\bstruct %s\b", r"\b%s\(\w+, \d+\)\s*extends\b"):
                match = re.search(pattern % re.escape(struct), text)
                if not match:
                    continue
                at = match.start()
                opening = text.find("{", at)
                if field and opening >= 0:
                    inside = re.search(r"\b%s\s*:" % re.escape(field), text[opening:matching(text, opening)])
                    if inside is None:
                        base = dict(self.rust.structs.get(struct, ())).get("base")
                        if base:
                            return self.locate(base, field)
                    else:
                        at = opening + inside.start()
                return file, text.count("\n", 0, at) + 1
        return None, None

    # -- layouts

    def layouts(self, messages):
        for name, package in self.profile["baselines"].items():
            self.package(name, package[self.side])
        for name, message in messages.items():
            if name in self.rust.messages:
                self.message(name, message)

    def package(self, name, expected):
        struct = self.rust.packages.get(name)
        if struct is None:
            self.differs((name,), MISMATCHED, name, "no Rust package", "%d fields" % len(expected))
            return
        self.count("packages")
        try:
            fields = self.rust.fields(struct)
        except Unresolved as error:
            self.differs((name,), MISMATCHED, name, "cannot read %s: %s" % (struct, error))
            return
        if len(fields) != len(expected):
            self.differs((name, "count"), MISMATCHED, name, "field count of %s" % struct,
                         len(expected), len(fields), *self.locate(struct))
        names = [_expected_name((("baselines", field["name"]),), self.side) for field in expected]
        for index, field in enumerate(expected):
            where = "%s[%d] %s" % (name, index, field["name"])
            if index >= len(fields):
                self.differs((name, index), MISMATCHED, where, "missing in %s" % struct, field["resolved_type"])
                continue
            own, kind = fields[index]
            self.count("fields")
            place = self.locate(struct, own)
            if _plain(own) != names[index] and _plain(own) in names:
                problem = ("order", names.index(_plain(own)), index)
            else:
                problem = self.value(field, kind, own)
                if problem is None and _plain(own) != names[index]:
                    problem = ("name", field["name"], own)
            if problem:
                self.differs((name, index, problem[0]), MISMATCHED, where, *problem, *place)

    def expected(self, field):
        return _written(trace(field["wire_type"], self.structs))

    def value(self, field, kind, own):
        """How the type of a Rust field differs from a C++ one, as `(problem, profile, rust)`."""
        try:
            got = self.rust.leaves(kind)
        except Unresolved as error:
            return "cannot read %s: %s" % (own, error), None, None
        expected = self.expected(field)
        problem = _compare(strip(expected), strip(got))
        if problem:
            return problem, _describe(strip(expected), field["resolved_type"]), kind
        return _compare_names(expected, got, self.side)

    def message(self, name, message):
        struct, expression = self.rust.messages[name]
        self.count("messages")
        fields = [(field, leaf) for field in message["fields"]
                  for leaf in under(name, field["name"], self.expected(field))]
        try:
            got = self.rust.written(struct)
            members = self.rust.members(struct, expression)
        except Unresolved as error:
            self.differs((name,), MISMATCHED, name, "cannot read %s: %s" % (struct, error))
            return
        if members != len(message["fields"]):
            # AutoByteStream::unpack skips the count, so this is a deviation the client tolerates.
            self.differs((name, "count"), WARNING, name, "MEMBERS of %s" % struct, len(message["fields"]),
                         members, *self.locate(struct))
        names = [_expected_name(leaf.path, self.side) for _, leaf in fields]
        others = [_rust_name(leaf.path) for leaf in got]
        for index in range(max(len(fields), len(got))):
            field, leaf = fields[index] if index < len(fields) else (None, None)
            other = got[index] if index < len(got) else None
            own = other.path[0][1] if other else None
            where = "%s.%s" % (name, field["name"] if field else own)
            if leaf is None or other is None:
                self.differs((name, index), MISMATCHED, where,
                             "missing in %s" % struct if other is None else "not in the profile",
                             leaf and show(*strip([leaf])), other and show(*strip([other])),
                             *self.locate(struct, own))
                return
            layout = _compare(strip([leaf]), strip([other]))
            if names[index] != others[index] and (names[index] in others or others[index] in names):
                problem = ("order", show_names([leaf]), show_names([other]))
            elif layout:
                kind = dict(self.rust.structs[struct]).get(own, show(*strip([other])))
                problem = (layout, _describe(strip([leaf]), field["resolved_type"]), kind)
            else:
                problem = _compare_names([leaf], [other], self.side)
            if problem:
                self.differs((name, index, problem[0]), MISMATCHED, where, *problem, *self.locate(struct, own))

    # -- behaviour the layout does not show

    def arrangements(self):
        """Arrangement numbers on the wire must leave room for the `anything` slots, and lead to the
        slots that a character and its outfit need."""
        slots = self.profile["slots"]
        if not slots:
            self.add(INFO, "slots", "not checked: the profile has no game data")
            return
        first = slots["anything_slot_count"]
        names = [name for name in sorted(self.rust.constants) if "ARRANGEMENT" in name]
        if not names:
            self.add(MISMATCHED, "slots.first_template_arrangement", "no Rust constant names an arrangement",
                     first)
        for name in names:
            _, file, line = self.rust.constants[name]
            self.checked["constants"] += 1
            if name in OTHER_ARRANGEMENTS:
                arrangement, slot = OTHER_ARRANGEMENTS[name]
                self.leads_to(slots, name, arrangement, slot, file, line)
                continue
            if self.rust.number(name) != first:
                used = [str(i + 1) for i, text in enumerate(self.rust.files[file].split("\n"))
                        if re.search(r"\b%s\b" % name, text) and i + 1 != line]
                self.add(MISMATCHED, "slots.first_template_arrangement",
                         "%s, used on lines %s" % (name, ", ".join(used)), first, self.rust.number(name),
                         file, line)
                continue
            for arrangement, slot in REQUIRED_ARRANGEMENTS.items():
                self.leads_to(slots, name, arrangement, slot, file, line)

    def leads_to(self, slots, name, arrangement, slot, file, line):
        found = [option["index"] for option in slots["arrangements"].get(arrangement, ())
                 if slot in option["slots"]]
        if self.rust.number(name) not in found:
            self.add(MISMATCHED, "arrangements." + arrangement, "%s does not lead to %s" % (name, slot),
                     ", ".join(map(str, found)) or "absent", self.rust.number(name), file, line)

    def movement(self):
        """Constants the Edge writes into CREO 4, which the client uses to predict movement."""
        expected = self.profile["creature_movement"]
        if not expected:
            self.add(INFO, "creature_movement", "not checked: the profile has no game data")
            return
        struct = self.rust.packages.get("CREO4", "")
        wanted = {"walk_speed": expected.get("walk_speed"),
                  "run_speed": expected.get("run_speed"),
                  "slope_mod_percent": expected.get("slope_mod_percent"),
                  "water_mod_percent": expected.get("water_mod_percent")}
        if "slope_mod_angle_degrees" in expected:
            wanted["slope_mod_angle"] = round(math.radians(expected["slope_mod_angle_degrees"]), 4)
        found = set()
        for file, text in self.rust.files.items():
            for name in sorted(wanted):
                pattern = r"\b%s:\s*(-?[\d.]+)\s*," % name
                for match in re.finditer(pattern, text):
                    if not self._writes_movement(text, match.start(), struct, name):
                        continue
                    self.checked["constants"] += 1
                    found.add(name)
                    value = float(match.group(1))
                    if wanted[name] is not None and not math.isclose(value, wanted[name], abs_tol=1e-3):
                        self.add(WARNING, "creature_movement." + name, "differs from the player template",
                                 wanted[name], value, file, text.count("\n", 0, match.start()) + 1)
        for name in sorted(set(wanted) - found):
            self.add(INFO, "creature_movement." + name, "no literal value in the Rust sources", wanted[name])

    @staticmethod
    def _writes_movement(text, at, struct, name):
        # The run speed is configured with the scene. The rest is written where CREO 4 is built.
        return name == "run_speed" or any(
            match.end() <= at < matching(text, match.end() - 1)
            for match in re.finditer(r"(?<![\w:])%s\s*\{" % re.escape(struct), text)
            if not re.search(r"\bstruct\s+$", text[:match.start()]))


def _written(leaves):
    """Simplifies optional parts: an array of no elements writes nothing, as does an absent one."""
    found = []
    for path, atom in leaves:
        if isinstance(atom, tuple) and atom[0] == "optional":
            inner = atom[1]
            if len(inner) == 1 and isinstance(inner[0].atom, tuple) and inner[0].atom[0] == "array":
                path, atom = path + inner[0].path, inner[0].atom
            else:
                continue  # Written only if a flag before it is set.
        elif isinstance(atom, tuple):
            atom = (atom[0], tuple(_written(atom[1])))
        found.append(Leaf(path, atom))
    return found


def _compare_names(expected, got, side):
    """Finds values of equal types that belong to other members, as `(problem, profile, rust)`."""
    names = [_expected_name(leaf.path, side) for leaf in expected]
    moved = displaced(names, [_rust_name(leaf.path) for leaf in got])
    if moved is not None:
        return "order" if moved else "name", show_names(expected), show_names(got)
    for left, right in zip(expected, got):
        if isinstance(left.atom, tuple) and right.atom[0] != "delta_any":
            problem = _compare_names(left.atom[1], right.atom[1], side)
            if problem:
                return problem
    return None


def _compare(expected, got):
    """Describes what differs, or returns `None`."""
    if len(expected) != len(got):
        return "layout"
    for left, right in zip(expected, got):
        if compare_atoms(left, right) == MISMATCH:
            kinds = [atom[0] if isinstance(atom, tuple) else "scalar" for atom in (left, right)]
            return "type" if kinds[0] == kinds[1] else "container"
    return None


def _describe(atoms, resolved):
    return "%s, written as %s" % (resolved, ", ".join(map(show, atoms)))
