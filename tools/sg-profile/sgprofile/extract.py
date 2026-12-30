"""Builds a Galaxy Profile from a server tree, and optionally its client and game data."""

import os
import re
import subprocess

from . import SCHEMA_VERSION, ProfileError
from .cpp import (Layouts, SourceTree, Unresolved, evaluate, has_condition, matching, split_top_level,
                  statements, strip_comments)
from .parity import parity

# Audience of a package: its number on the wire and the enumerator that defines it.
PACKAGES = {
    "authClientServer": (1, "BASELINES_CLIENT_SERVER"),
    "shared": (3, "BASELINES_SHARED"),
    "authClientServer_np": (4, "BASELINES_CLIENT_SERVER_NP"),
    "shared_np": (6, "BASELINES_SHARED_NP"),
    "firstParentAuthClientServer": (8, "BASELINES_FIRST_PARENT_CLIENT_SERVER"),
    "firstParentAuthClientServer_np": (9, "BASELINES_FIRST_PARENT_CLIENT_SERVER_NP"),
}
# Object tag: its server and client class, and the packages a Shared Space uses.
OBJECTS = {
    "BUIO": ("BuildingObject", "BuildingObject", (3, 6)),
    "CREO": ("CreatureObject", "CreatureObject", (1, 3, 4, 6)),
    "PLAY": ("PlayerObject", "PlayerObject", (3, 6, 8, 9)),
    "SCLT": ("CellObject", "CellObject", (3, 6)),
    "TANO": ("TangibleObject", "TangibleObject", (3, 6)),
}
# Objects whose game-layer subclass adds fields under the same tag.
GAME_LAYER_OBJECTS = ("CREO", "PLAY")

# `package_data.txt` names, in the order make_packages.pl emits them, by audience.
GENERATED_ORDER = {
    "shared": ("shared",),
    "authClientServer": ("client", "authClientServer"),
    "shared_np": ("shared_np",),
    "authClientServer_np": ("client_np", "authClientServer_np"),
    "firstParentAuthClientServer": ("parentClient", "firstParentAuthClientServer"),
    "firstParentAuthClientServer_np": ("firstParentAuthClientServer_np",),
}
IGNORED_PACKAGES = {"server", "server_np", "none"}

SERVER_CALLS = {
    "Shared": "shared",
    "AuthClientServer": "authClientServer",
    "FirstParentAuthClientServer": "firstParentAuthClientServer",
}
CLIENT_CALLS = {
    "Shared": "shared",
    "ClientServer": "authClientServer",
    "AuthClient": "authClientServer",
    "AuthClientServer": "authClientServer",
    "FirstParentClientServer": "firstParentAuthClientServer",
    "FirstParentAuthClientServer": "firstParentAuthClientServer",
}

MESSAGES = (
    "LoginClientId", "LoginClientToken", "LoginEnumCluster", "LoginClusterStatus",
    "EnumerateCharacterId", "ClientIdMsg", "ClientPermissionsMessage", "SelectCharacter",
    "LogoutMessage", "CmdStartScene", "CmdSceneReady", "SceneCreateObjectByCrc",
    "SceneEndBaselines", "SceneDestroyObject", "UpdateContainmentMessage",
    "UpdateTransformMessage", "UpdateTransformWithParentMessage", "BaselinesMessage",
    "DeltasMessage", "ObjControllerMessage", "SuiCreatePageMessage", "SuiEventNotification",
    "SuiForceClosePage", "ParametersMessage", "ErrorMessage", "ChatSystemMessage",
)
CONTROLLER_MESSAGES = (
    "CM_netUpdateTransform", "CM_netUpdateTransformWithParent", "CM_spatialChatSend",
    "CM_spatialChatReceive", "CM_commandQueueEnqueue", "CM_commandQueueRemove",
    "CM_socialReceive", "CM_socialSend", "CM_setPosture", "CM_teleportAck",
)
NETWORK_DEFAULTS = (
    "crcBytes", "maxRawPacketSize", "fragmentSize", "oldestUnacknowledgedTimeout",
    "noDataTimeout", "keepAliveDelay", "resendDelayAdjust", "resendDelayPercent",
    "maxOutstandingBytes", "maxOutstandingPackets", "maxInstandingPackets", "maxDataHoldTime",
    "congestionWindowMinimum", "reliableOverflowBytes",
)

GAME_DATA = os.path.join("dsrc", "sku.0", "sys.shared", "compiled", "game")
SLOTS = os.path.join("abstract", "slot")
PLAYER_OBJECT = "arrangement_player_object"


def extract(server, client=None, dsrc=None):
    """Returns a profile. Whatever could not be resolved is listed under `unresolved`."""
    tree = SourceTree(server, ("/serverGame/", "/SwgGameServer/"),
                      {"WIN32": False, "_WIN32": False, "PLATFORM_WIN32": False})
    problems = []
    layouts = Layouts(tree)
    if dsrc is None and os.path.isdir(os.path.join(server, GAME_DATA)):
        dsrc = os.path.join(server, GAME_DATA)
    warnings = []
    baselines = _server_baselines(tree, layouts, problems, warnings)
    profile = {
        "schema_version": SCHEMA_VERSION,
        "sources": {"server": _source(server, tree.root)},
        "network_version_id": _constant(problems, "server network_version_id", _network_version, tree),
        "attributes_count": _constant(problems, "server attributes_count", _attributes_count, tree),
        "baselines": {name: {"server": fields} for name, fields in baselines.items()},
        "messages": _messages(tree, layouts, problems, "server"),
        "controller_messages": _controller_messages(tree, problems),
        "network_defaults": _network_defaults(tree, problems),
        "structs": layouts.structs,
        "slots": None,
        "creature_movement": None,
        "templates": None,
        "client": None,
        "server_client_parity": None,
    }
    if dsrc:
        if not os.path.isdir(dsrc):
            raise ProfileError("%s is not a directory" % dsrc)
        profile["sources"]["game_data"] = _source(dsrc, dsrc)
        profile["slots"] = read_slots(dsrc, warnings)
        profile["creature_movement"] = _movement(dsrc)
        profile["templates"] = _templates(dsrc)
    if client:
        _add_client(profile, client, problems)
    profile["sources"]["server"]["files_digest"] = tree.digest()
    profile["warnings"] = sorted(set(warnings))
    profile["unresolved"] = problems
    return profile


def _add_client(profile, client, problems):
    tree = SourceTree(client, ("/clientGame/",), {"WIN32": True, "_WIN32": True, "PLATFORM_WIN32": True})
    layouts = Layouts(tree)
    for name, fields in _client_baselines(tree, layouts, problems).items():
        profile["baselines"][name]["client"] = fields
    profile["client"] = {
        "network_version_id": _constant(problems, "client network_version_id", _network_version, tree),
        "attributes_count": _constant(problems, "client attributes_count", _attributes_count, tree),
        "messages": _messages(tree, layouts, problems, "client"),
        "controller_messages": _controller_messages(tree, problems),
        "network_defaults": _network_defaults(tree, problems),
        "structs": layouts.structs,
    }
    profile["sources"]["client"] = dict(_source(client, tree.root), files_digest=tree.digest())
    profile["server_client_parity"] = parity(profile)


def _source(root, checkout):
    """Identifies a checkout without exposing where it lives on this machine."""
    git = ["git", "--no-optional-locks", "-C", checkout, "rev-parse", "HEAD"]
    try:
        found = subprocess.run(git, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=10)
        revision = found.stdout.decode().strip() if found.returncode == 0 else None
    except (OSError, subprocess.TimeoutExpired):
        revision = None
    return {"repository": os.path.basename(os.path.abspath(root)), "revision": revision}


def _problem(problems, where, error):
    problems.append({"where": where, "error": str(error)})


# -- constants


def _constant(problems, where, read, tree):
    """What `read` finds in the tree, or `None` if the source does not decide it."""
    try:
        return read(tree)
    except Unresolved as error:
        _problem(problems, where, error)
        return None


def _network_version(tree):
    path = tree.file("GameNetworkMessage.cpp", "sharedNetworkMessages")
    match = re.search(r"\bNetworkVersionId\s*(?:=|\()\s*\"([^\"]+)\"", tree.text(path))
    if not match:
        raise Unresolved("GameNetworkMessage.cpp does not define NetworkVersionId")
    tree.settled("NetworkVersionId", path, match.start())
    return match.group(1)


def _attributes_count(tree):
    path = tree.file("Attributes.def", required=False) or tree.file("Attributes.h")
    text = tree.text(path)
    match = re.search(r"\bNumberOfAttributes\s*=\s*(\d+)", text)
    if match:
        tree.settled("NumberOfAttributes", path, match.start())
        return int(match.group(1))
    match = re.search(r"\benum\b[^{]*\{([^}]*\bNumberOfAttributes\b)", text)
    if not match:
        raise Unresolved("%s does not define NumberOfAttributes" % path)
    tree.settled("NumberOfAttributes", path, match.start(), match.end())
    values = _enumerators(match.group(1))
    if "NumberOfAttributes" not in values:
        raise Unresolved("%s does not give NumberOfAttributes a constant value" % path)
    return values["NumberOfAttributes"]


def _enumerators(body):
    """The values of an enumeration. Those that need more than arithmetic are left out."""
    values, value = {}, -1
    for entry in split_top_level(re.sub(r"(?m)^\s*#.*$", "", body)):
        name, _, given = entry.strip().partition("=")
        if not name.strip():
            continue
        if given.strip():
            value = values[given.strip()] if given.strip() in values else evaluate(given)
        elif value is not None:
            value += 1
        if value is not None:
            values[name.strip()] = value
    return values


def _controller_messages(tree, problems):
    path = tree.file("GameControllerMessage.def", "sharedFoundation")
    text = tree.text(path)
    opening = text.index("{", text.index("enum"))
    closing = matching(text, opening)
    try:
        tree.settled("GameControllerMessage", path, opening, closing)
    except Unresolved as error:
        _problem(problems, "controller_messages", error)
        return {}
    values = _enumerators(text[opening + 1:closing])
    for name in CONTROLLER_MESSAGES:
        if name not in values:
            _problem(problems, "controller_messages." + name, "not defined")
    return {name: values[name] for name in CONTROLLER_MESSAGES if name in values}


def _network_defaults(tree, problems):
    path = tree.file("ConfigSharedNetwork.cpp")
    given, conditional = {}, set()
    for match in re.finditer(r"\bKEY_INT\s*\(\s*(\w+)\s*,\s*([^;]+?)\s*\)\s*;", tree.text(path)):
        given[match.group(1)] = match.group(2)
        if tree.conditional(path, match.start(), match.end()):
            conditional.add(match.group(1))
    found = {}
    for name in NETWORK_DEFAULTS:
        default = evaluate(given[name]) if name in given else None
        if name in conditional:
            _problem(problems, "network_defaults." + name, "depends on an unknown preprocessor condition")
        elif default is None:
            _problem(problems, "network_defaults." + name, "no integer default")
        else:
            found[name] = default
    return found


# -- baselines


def _package_numbers(tree):
    """Checks the package numbers this tool relies on against `BaselinesMessage`."""
    path = tree.file("BaselinesMessage.h", "sharedNetworkMessages")
    match = re.search(r"\benum\b[^{;]*\{([^}]*BASELINES_[^}]*)\}", tree.text(path))
    if match:
        tree.settled("The package numbers", path, match.start(), match.end())
    values = _enumerators(match.group(1)) if match else {}
    for audience, (number, enumerator) in PACKAGES.items():
        if values.get(enumerator) != number:
            raise ProfileError("%s is %s, expected %d" % (enumerator, values.get(enumerator), number))


def _server_baselines(tree, layouts, problems, warnings):
    _constant(problems, "server package numbers", _package_numbers, tree)
    parents, generated = _generated_registrations(tree, problems, warnings)
    found = {}
    for tag, (leaf, _, wanted) in OBJECTS.items():
        chain = _chain(leaf, parents)
        if tag in GAME_LAYER_OBJECTS:
            game = tree.subclasses(leaf, "game/server/application/SwgGameServer/")
            if len(game) > 1:
                _problem(problems, tag, "several game-layer classes: %s" % ", ".join(game))
            chain += game[:1]
        registrations = []
        for name in chain:
            registrations += [(name,) + entry for entry in generated.get(name, ())]
            path = tree.file(name + ".cpp", "/object/")
            registrations += [(name,) + entry
                              for entry in _calls(tree, path, name, SERVER_CALLS, problems, "server")]
        found.update(_describe(tree, layouts, problems, tag, wanted, registrations, "server",
                               ("/serverGame/", "/SwgGameServer/")))
    return found


def _chain(leaf, parents):
    chain = [leaf]
    while parents.get(chain[0]):
        chain.insert(0, parents[chain[0]])
    if chain[0] != "ServerObject":
        raise ProfileError("%s does not derive from ServerObject" % leaf)
    return chain


def _generated_registrations(tree, problems, warnings):
    """Registrations make_packages.pl generates, by class: `(audience, member)` in wire order.

    `package_data.txt` is what a build generates `Packager.cpp` from. A checked-in `Packager.cpp` is
    compared with it, and stands in for it if there is none.
    """
    data = _codegen_file(tree, "package_data.txt")
    path = tree.file("Packager.cpp", required=False)
    compiled = _packager(tree, path, problems) if path else {}
    if data is None:
        if not compiled:
            raise ProfileError("neither package_data.txt nor Packager.cpp found")
        parents = {}
        for name in compiled:
            block = tree.block(name, "/serverGame/")
            parents[name] = block.bases[0] if block and block.bases else None
        return {k: v if v in compiled else None for k, v in parents.items()}, compiled
    parents, generated = parse_package_data(data, problems)
    for name in sorted(set(generated) & set(compiled)):
        for audience in PACKAGES:
            expected = [entry for entry in generated[name] if entry[0] == audience]
            if expected != [entry for entry in compiled[name] if entry[0] == audience]:
                warnings.append("Packager.cpp is out of date: %s %s differs from package_data.txt"
                                % (name, audience))
    return parents, generated


def _codegen_file(tree, name):
    """Reads a file that is not C++."""
    path = os.path.join(tree.root, "engine", "server", "library", "codegen", name)
    if not os.path.exists(path):
        return None
    with open(path, encoding="latin-1") as source:
        return source.read()


def parse_package_data(text, problems):
    parents, members, table = {}, {}, 0
    known = {name for names in GENERATED_ORDER.values() for name in names} | IGNORED_PACKAGES
    for line in text.splitlines():
        words = line.partition("#")[0].split(None, 4)
        if not words:
            continue
        if words == ["end"]:
            table += 1
        elif table == 0:
            parents[words[0].lstrip("-")] = words[1] if len(words) > 1 else None
        elif table == 1:
            if len(words) < 3 or words[2] not in known:
                _problem(problems, "package_data.txt", "cannot read: %s" % line.strip())
                continue
            owner, member, package = words[:3]
            command = words[4].split()[0] if len(words) > 4 else "-"
            if package not in IGNORED_PACKAGES and command != "-":
                _problem(problems, "%s.%s" % (owner, member), "registered by custom code: %s" % command)
            members.setdefault((owner, package), []).append(member)
    generated = {}
    for (owner, _) in members:
        generated[owner] = [(audience, member) for audience, names in GENERATED_ORDER.items()
                            for name in names for member in members.get((owner, name), ())]
    return parents, generated


def _packager(tree, path, problems):
    text = tree.text(path)
    owners = re.findall(r"\bvoid\s+(\w+)::addMembersToPackages\s*\(\s*\)\s*\{", text)
    return {owner: _calls(tree, path, owner, SERVER_CALLS, problems, "Packager.cpp")
            for owner in owners}


def _calls(tree, path, owner, calls, problems, side):
    """`(audience, member)` of each registration in the methods of `owner`, in source order."""
    found = []
    pattern = re.compile(r"\badd(%s)Variable(_np)?\s*\(\s*\**\s*(\w+)\s*\)" % "|".join(calls))
    unread = re.compile(
        r"\badd(?:Shared|\w*Client\w*)Variable(?:_np)?\s*\(|"
        r"\bm_(?:shared|\w*[cC]lientServer)Package(?:_np)?\s*(?:\.\s*addVariable\b|\))")
    for method, _, conditional, body in tree.functions(path, owner):
        if re.match(r"add(%s)Variable(_np)?$" % "|".join(calls), method):
            continue  # The definition of a registration function.
        registrations = list(pattern.finditer(body))
        for match in registrations:
            audience = calls[match.group(1)] + (match.group(2) or "")
            found.append((audience, match.group(3)))
        where = "%s %s::%s" % (side, owner, method)
        if len(registrations) != len(unread.findall(body)):
            _problem(problems, where, "a registration is not of the form addXVariable(member)")
        if registrations and conditional:
            _problem(problems, where, "the method depends on an unknown preprocessor condition")
        if registrations:
            _reject_conditional(problems, where, body, [match.start() for match in registrations])
    return found


def _conditional_registration_reason(body, positions):
    """Returns why one of `positions` may not always run, or `None` if all run unconditionally."""
    if not positions:
        return None
    if re.search(r"(?m)^\s*#\s*(if|elif|else)", body[:positions[-1]]):
        return "a registration depends on an unknown preprocessor condition"
    for position in positions:
        for match in re.finditer(r"\b(?:if|for|while|switch)\s*(\()", body[:position]):
            opening = re.compile(r"\s*(\{)?").match(body, matching(body, match.start(1)) + 1)
            end = matching(body, opening.start(1)) if opening.group(1) else body.find(";", opening.end())
            if end < 0:
                end = len(body)
            if opening.end() <= position <= end:
                return "a registration is conditional"
        for match in re.finditer(r"\b(?:else|do)\b", body[:position]):
            opening = re.compile(r"\s*(\{)?").match(body, match.end())
            end = matching(body, opening.start(1)) if opening.group(1) else body.find(";", opening.end())
            if end < 0:
                end = len(body)
            if opening.end() <= position <= end:
                return "a registration is conditional"
        stmt_start = max(body.rfind(";", 0, position), body.rfind("{", 0, position), body.rfind("}", 0, position)) + 1
        stmt_end = body.find(";", position)
        statement = body[stmt_start:len(body) if stmt_end < 0 else stmt_end]
        if "?" in statement and ":" in statement:
            return "a registration is conditional"
        if re.search(r"\breturn\b", body[:position]):
            return "a registration follows a return statement"
    return None


def _reject_conditional(problems, where, body, positions):
    """Registrations must all run, or the number of fields would depend on more than the source."""
    reason = _conditional_registration_reason(body, positions)
    if reason:
        _problem(problems, where, reason)


def _describe(tree, layouts, problems, tag, wanted, registrations, side, hints):
    found = {}
    for audience, (number, _) in PACKAGES.items():
        if number not in wanted:
            continue
        package = "%s%d" % (tag, number)
        fields = found[package] = []
        for owner, registered, member in registrations:
            if registered != audience:
                continue
            try:
                block = None
                for hint in hints:
                    block = block or tree.block(owner, hint)
                if block is None:
                    raise Unresolved("class %s not found" % owner)
                declared, scope = tree.member(member, block)
                field = layouts.field(member, declared, scope)
            except (Unresolved, ValueError) as error:
                where = "%s %s.%s" % (side, package, member)
                _problem(problems, where, error)
                field = {"name": member, "cpp_type": None, "resolved_type": None,
                         "container": None, "wire_type": "unresolved", "error": str(error)}
            fields.append(dict(field, declared_by=owner))
        if not fields:
            _problem(problems, "%s %s" % (side, package), "no fields found")
    return found


def _client_chain(tree, leaf):
    chain, name = [], leaf
    while name:
        chain.insert(0, name)
        block = tree.block(name, "/clientGame/")
        if block is None:
            raise ProfileError("client class %s not found" % name)
        name = block.bases[0] if name != "ClientObject" and block.bases else None
    if chain[0] != "ClientObject":
        raise ProfileError("client class %s does not derive from ClientObject" % leaf)
    return chain


def _client_baselines(tree, layouts, problems):
    found = {}
    for tag, (_, leaf, wanted) in OBJECTS.items():
        registrations = []
        try:
            chain = _client_chain(tree, leaf)
        except Unresolved as error:
            _problem(problems, "client %s" % tag, error)
            chain = []
        for name in chain:
            path = tree.file(name + ".cpp", "/clientGame/src/shared/object/")
            registrations += [(name,) + entry
                              for entry in _calls(tree, path, name, CLIENT_CALLS, problems, "client")]
        found.update(_describe(tree, layouts, problems, tag, wanted, registrations, "client",
                               ("/clientGame/",)))
    return found


# -- messages


def _messages(tree, layouts, problems, side):
    return {name: _message(tree, layouts, problems, name, side) for name in MESSAGES}


def _message(tree, layouts, problems, name, side):
    fields, message = [], {}
    try:
        block = tree.block(name, "/sharedNetworkMessages/")
        if block is None:
            raise Unresolved("class not found")
        chain = [owner for owner in tree.ancestry(block) if "/sharedNetworkMessages/" in owner.path]
        names = [owner.name for owner in chain]
        if "GameNetworkMessage" not in names:
            raise Unresolved("does not derive from GameNetworkMessage")
        variants = []
        for owner in reversed(chain[:names.index("GameNetworkMessage")]):
            reading, *others = [[layouts.field(member, *tree.member(member, owner)) for member in members]
                                for members in _constructors(tree, owner)]
            # A variant of one class goes with what the other classes of the message read.
            variants = [variant + reading for variant in variants] + [fields + other for other in others]
            fields += reading
        if variants:
            message["constructor_variants"] = variants
    except (Unresolved, ProfileError, ValueError) as error:
        _problem(problems, "%s messages.%s" % (side, name), error)
        message["error"] = str(error)
    # The name's CRC is archived first, as a member of its own.
    return dict(message, fields=fields, operand_count=len(fields) + 1)


def _constructors(tree, owner):
    """The members a message reads, then those of every constructor that registers other ones.

    A message that is sent is packed from the list of the constructor that made it.
    """
    header = tree.text(owner.path)
    paths = [owner.path]
    sibling = owner.path[:-2] + ".cpp"
    if tree.has(sibling):
        paths.insert(0, sibling)
    bodies = []
    for path in paths:
        bodies += [(parameters, conditional, body) for name, parameters, conditional, body
                   in tree.functions(path, owner.name, re.escape(owner.name)) if name == owner.name]
    inline = re.search(r"\bclass\s+%s\b[^;{]*(\{)" % re.escape(owner.name), header)
    if inline:
        body = header[inline.end():matching(header, inline.start(1))]
        for statement, conditional in statements(body):
            match = re.search(r"(?<!~)\b%s\s*(\()" % re.escape(owner.name), statement)
            if match and statement.endswith("}"):
                closing = matching(statement, match.start(1))
                opening = statement.find("{", closing)
                bodies.append((statement[match.end():closing], conditional, statement[opening + 1:-1]))
    if not bodies:
        raise Unresolved("no constructor of %s found" % owner.name)
    variants = []
    for parameters, conditional, body in bodies:
        if conditional or has_condition(body):
            raise Unresolved("a constructor of %s depends on an unknown preprocessor condition" % owner.name)
        members, saw_exit = [], False
        for stmt, stmt_conditional in statements(body):
            cleaned = stmt.strip()
            if re.search(r"\baddVariable\b", cleaned):
                if stmt_conditional:
                    raise Unresolved("a constructor of %s depends on an unknown preprocessor condition" % owner.name)
                if saw_exit:
                    raise Unresolved("a constructor of %s registers a variable conditionally" % owner.name)
                match = re.fullmatch(
                    r"(?:(?:[A-Za-z_]\w*(?:::[A-Za-z_]\w*)*::|this\s*->)\s*)?addVariable\s*\(\s*\**\s*(\w+)\s*\)",
                    cleaned,
                )
                if not match:
                    raise Unresolved("a constructor of %s registers a variable conditionally or in an unsupported form" % owner.name)
                members.append(match.group(1))
            if re.search(r"\b(?:return|throw|goto)\b", cleaned):
                saw_exit = True
        if len(members) != len(re.findall(r"\baddVariable\b", body)):
            raise Unresolved("a constructor of %s registers a variable conditionally or in an unsupported form" % owner.name)
        variants.append((bool(re.search(r"\bReadIterator\b", parameters)), members))
    # Prefer the constructor that unpacks: a receiver needs every member it lists.
    reading = [members for unpacks, members in variants if unpacks] or [variants[0][1]]
    if any(members != reading[0] for members in reading):
        raise Unresolved("the unpacking constructors of %s disagree" % owner.name)
    return reading[:1] + sorted(members for _, members in variants if members != reading[0])


# -- game data


def read_slots(game_data, warnings=None):
    """Reads slot definitions and arrangements.

    An object may first be put into any `anything` slot, so arrangement numbers on the wire start
    with one for each of those. The arrangements of its template follow.
    """
    root = os.path.join(game_data, SLOTS)
    path = os.path.join(root, "slot_definition", "slot_definitions.mif")
    if not os.path.exists(path):
        raise ProfileError("no slot_definitions.mif under %s" % game_data)
    with open(path, encoding="latin-1") as source:
        text = strip_comments(source.read())
    text = re.sub(r"(?m)^\s*#\s*define\b(?:[^\n]*\\\n)*[^\n]*", "", text)
    slots, anything = [], []
    for kind, name in re.findall(r"\bDEFINE_(\w+)_SLOT\s*\(\s*\"([^\"]+)\"", text):
        slots.append(name)
        if kind == "ANYTHING":
            anything.append(name)
    if not slots:
        raise ProfileError("no slots in %s" % path)
    directory = os.path.join(root, "arrangement")
    arrangements = {}
    for parent, directories, files in os.walk(directory):
        directories.sort()
        for file in sorted(files):
            if file.endswith(".mif"):
                name = os.path.relpath(os.path.join(parent, file), directory)[:-4].replace(os.sep, "/")
                arrangements[name] = _arrangement(os.path.join(parent, file), len(anything))
    if PLAYER_OBJECT not in arrangements:
        raise ProfileError("no %s.mif under %s" % (PLAYER_OBJECT, directory))
    if warnings is not None:
        for name, arrangement in arrangements.items():
            for unknown in sorted({s for option in arrangement for s in option["slots"]} - set(slots)):
                warnings.append("arrangement %s uses undefined slot %s" % (name, unknown))
    return {
        "anything_slots": anything,
        "anything_slot_count": len(anything),
        "slot_names": slots,
        "arrangements": arrangements,
    }


def _arrangement(path, first):
    with open(path, encoding="latin-1") as source:
        text = strip_comments(source.read())
    options = []
    for match in re.finditer(r"\bchunk\s+\"ARG ?\"\s*(\{)", text):
        body = text[match.end():matching(text, match.start(1))]
        options.append({"index": first + len(options), "slots": re.findall(r"\bcstring\s+\"([^\"]*)\"", body)})
    return options


def _templates(game_data):
    """Client object templates a player character needs: its ghost, and a body for each species."""
    found = []
    for directory in ("object/player", "object/creature/player"):
        path = os.path.join(game_data, *directory.split("/"))
        for name in sorted(os.listdir(path)) if os.path.isdir(path) else ():
            if name.startswith("shared_") and name.endswith(".tpf"):
                found.append("%s/%s.iff" % (directory, name[:-4]))
    return found


def _movement(game_data):
    """Movement constants of player species, which the server copies into CREO 4 on creation."""
    path = os.path.join(game_data, "object", "creature", "player", "base", "shared_base_player.tpf")
    if not os.path.exists(path):
        return None
    with open(path, encoding="latin-1") as source:
        text = strip_comments(source.read())
    names = {
        "run_speed": r"speed\[MT_run\]", "walk_speed": r"speed\[MT_walk\]",
        "slope_mod_angle_degrees": "slopeModAngle", "slope_mod_percent": "slopeModPercent",
        "water_mod_percent": "waterModPercent",
    }
    found = {}
    for name, key in names.items():
        match = re.search(r"(?m)^\s*%s\s*=\s*(-?[\d.]+)" % key, text)
        if match:
            found[name] = float(match.group(1))
    return found
