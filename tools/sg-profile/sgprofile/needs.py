"""Says what the server of a galaxy still needs before its players can enter Shared Spaces."""

import json
import os
import re
import struct

from . import ProfileError
from .diff import BREAKING, diff
from .parity import describe, disagreements

# What a finding means. With a blocker, nobody can enter, or visitors look wrong. A gap keeps players out
# of some Shared Spaces, or leaves something out for them. A check needs a person.
READY, BLOCKER, GAP, CHECK = "READY", "BLOCKER", "GAP", "CHECK"
LEVELS = (BLOCKER, GAP, CHECK, READY)

SWG_SOURCE, CORE3 = "swg-source", "core3"
ENGINES = (SWG_SOURCE, CORE3)
FIRST_VISIT = {
    SWG_SOURCE: "The Edge adapter does it in a lab, without a game server.",
    CORE3: "It takes an adapter for this client, which this repository does not have: see "
           "docs/adr/0014-origin-runners-catalogs-and-transformers.md.",
}
# As `RESERVED_GALAXIES` in crates/sg-modules/src/naming.rs has them.
RESERVED_GALAXIES = ("sg", "space", "community", "client", "server", "shared")
# As in the same file.
MAX_NAME_BYTES = 128

CATALOG = os.path.join("crates", "sg-adapter-common", "src", "content_catalog.rs")
STARTER_LIST = os.path.join("crates", "sg-space", "src", "scene", "classic_base.txt")
CLASSIC_BASE = "sg.shared.assets.classic_base.v1"
WORLD = "sg.shared.assets.world."
SPATIAL = "sg.shared.capability.spatial.v1"
DOUBLE_HOOKS = "sg.server.capability.double_hooks.v1"
FLIGHT = "sg.shared.capability.flight.v1"

# Capabilities in the order in which a galaxy takes them on: what for, and what its adapter does for it.
CAPABILITIES = (
    (SPATIAL, "to enter at all: walking, speech, emotes, postures and windows",
     "shows the other visitors and passes on what each one does"),
    ("sg.shared.capability.scene.v1", "for objects, sounds, effects and most scripts",
     "shows objects and performances, and says who uses an object"),
    ("sg.shared.capability.world.v1", "for scenes with a world of their own",
     "has clients load the scene's own world, and knows their files from a list"),
    ("sg.server.capability.events.v1", "for scripts that react to what happens at home",
     "passes on what happened to a visitor"),
    (DOUBLE_HOOKS, "for a galaxy's own commands, triggers and tables",
     "follows rules, asks about commands and triggers, and answers calls and lookups"),
    ("sg.shared.capability.gameplay_display.v1", "for bars, states and numbers that a game shows",
     "shows attributes, states, floating text and acts"),
    (FLIGHT, "for scenes that ships fly through",
     "puts visitors into ships that are never saved, and passes on flight and shots"),
    ("sg.client.capability.assets_stream.v1", "for players who stream asset packs instead of installing them",
     "has clients mount packs while they load"),
)


def needs(profile, galaxy, engine, supports, client_files=None, client_table=None, server_table=None,
          proven=None, core_dir="."):
    """Returns the findings, worst first, each as `{level, topic, what, todo}`."""
    found = _Findings()
    if engine == CORE3:
        found.add(CHECK, "server", "this tool does not read the sources of Core3",
                  "compare its messages with those of its client by hand")
    elif profile is None:
        found.add(CHECK, "server", "nobody compared the server with its client",
                  "run `extract` with --server and --client, and pass the profile")
    else:
        _server(found, profile, proven)
    found.add(CHECK, "home", "a visit must not change anything that is saved",
              "read docs/adr/0009-visits-change-nothing-at-home.md before the first real player enters")
    _capabilities(found, galaxy, engine, supports)
    essential, starter = classic_base(core_dir)
    _client(found, profile, essential, starter, client_files, client_table, server_table)
    return sorted(found.entries, key=lambda entry: LEVELS.index(entry["level"]))


class _Findings:
    def __init__(self):
        self.entries = []

    def add(self, level, topic, what, todo=None):
        self.entries.append({"level": level, "topic": topic, "what": what, "todo": todo})


# ------------------------------------------------------------------ The server


def _server(found, profile, proven):
    version = profile["network_version_id"]
    if not profile["client"]:
        found.add(CHECK, "server", "the profile has no client sources, so nobody knows whether both agree",
                  "run `extract` again with --client")
    disagree = list(disagreements(profile))
    for entry in disagree:
        found.add(BLOCKER, "server", "%s: server and client disagree (%s), %s"
                  % (entry["where"], entry["problem"], describe(entry)),
                  "make both sides the same: such a client misreads what its own server sends")
    if profile["client"] and not disagree:
        found.add(READY, "server", "server and client agree on network version %s, %d packages and %d messages"
                  % (version, len(profile["baselines"]), len(profile["messages"])))
    if proven is None:
        return
    drift = [entry for entry in diff(proven, profile) if entry["impact"] in BREAKING]
    for entry in drift:
        found.add(GAP, "server", "%(impact)s %(where)s: %(change)s, %(before)s -> %(after)s" % entry,
                  "adapt the codecs of the adapter, and prove it again")
    if not drift:
        found.add(READY, "server", "nothing that an adapter relies on differs from the proven profile")


# ------------------------------------------------------------------ Capabilities


def _capabilities(found, galaxy, engine, supports):
    known = {name for name, _, _ in CAPABILITIES}
    for name in sorted(set(supports) - known):
        if _is_own(name, galaxy):
            found.add(READY, "supports", name)
        else:
            found.add(BLOCKER, "supports", "%s is nothing that %s can support" % (name, galaxy),
                      "names are <owner>.<where>.<kind>.<name>.v<N>, and only a galaxy's own modules are its to add")
    for name, purpose, work in CAPABILITIES:
        if name in supports:
            found.add(READY, "supports", name)
        elif name == FLIGHT and engine == CORE3:
            found.add(GAP, "supports", "%s: no adapter shows ships to clients of Core3" % name,
                      "leave it out for now")
        else:
            found.add(BLOCKER if name == SPATIAL else GAP, "supports", "%s, %s" % (name, purpose),
                      "the adapter %s" % work)
    if DOUBLE_HOOKS in supports:
        found.add(CHECK, "supports", "%s lets scripts ask for the galaxy's own commands and operations" % DOUBLE_HOOKS,
                  "run them where nothing is ever saved")


def _is_own(name, galaxy):
    """Whether a galaxy can publish something under this name, as crates/sg-modules has it (ADR-0013)."""
    found = re.fullmatch(r"%s\.(?:(?:client|server|shared)\.capability|server\.script|shared\.assets)"
                         r"(?:\.[a-z0-9_]+)+\.v([1-9][0-9]*)" % re.escape(galaxy), name)
    return found is not None and len(name) <= MAX_NAME_BYTES and int(found.group(1)) < 1 << 32


# ------------------------------------------------------------------ Client files


def classic_base(core_dir):
    """What visitors look like and where they stand, and the starter list for scenes, as templates."""
    try:
        with open(os.path.join(core_dir, CATALOG), encoding="utf-8") as source:
            essential = re.findall(r'pub const (\w+): &str =\s*"(object/[^"]+)";', source.read())
        with open(os.path.join(core_dir, STARTER_LIST), encoding="utf-8") as source:
            starter = [line.strip() for line in source if line.startswith("object/")]
    except OSError as error:
        raise ProfileError("cannot read the classic base pack: %s. Name the repository with --core" % error)
    if not essential or not starter:
        raise ProfileError("the lists of the classic base pack are empty")
    return dict((path, name) for name, path in essential), starter


def _client(found, profile, essential, starter, client_files, client_table, server_table):
    # A client creates an object only if its table knows the checksum that the server sends, and only if it
    # has the file as well.
    sources = []
    if client_table is not None:
        sources.append(("the client's template table", set(client_table.values())))
    if client_files is not None:
        sources.append(("the client files", client_files["templates"]))
    if not sources:
        found.add(CHECK, "client", "nobody compared the client with %s" % CLASSIC_BASE,
                  "make a list with `shared-core scene client-files <folders> --out client-files.json`, and "
                  "pass it with --client-files")
    for source, has in sources:
        _classic_base(found, essential, starter, has, source)
    if sources and all(path in has for _, has in sources for path in essential):
        found.add(READY, "client", "all %d templates that every Shared Space counts on are there" % len(essential))
    if client_files is not None and client_table is not None:
        listed = set(client_table.values())
        unlisted = sorted(set(client_files["templates"]) - listed)
        _some(found, GAP, "client files that the client's own template table lacks", unlisted,
              "add them to misc/object_template_crc_string_table.iff, or the client cannot create them")
        # A table that comes from the server also lists the server's own templates, which have no such file.
        lost = sorted(path for path in listed - set(client_files["templates"]) if _is_shared(path))
        _some(found, GAP, "templates in the client's own table that the client files lack", lost,
              "restore the files, or list every folder that the client loads: a client cannot create an object "
              "without its file")
    if client_files is not None:
        worlds = sorted(client_files["worlds"])
        if worlds:
            found.add(READY, "client", "%d worlds for scenes: %s" % (len(worlds), _list(worlds)))
        else:
            found.add(GAP, "client", "no world that scenes could use",
                      "include the folders with terrain/ and datatables/environment/ in the list")
    if client_table is not None and server_table is not None:
        _tables(found, client_table, server_table)
    if profile and profile["templates"] is not None:
        species = [path for path, name in sorted(essential.items()) if name.startswith("SPECIES")]
        _some(found, GAP, "species of %s that the server has no template for" % CLASSIC_BASE,
              [path for path in species if path not in profile["templates"]],
              "visitors of these species are shown as another one")


def _classic_base(found, essential, starter, has, source):
    missing = [path for path in sorted(essential) if path not in has]
    worn = [path for path in missing if essential[path].startswith("WEARABLE")]
    needed = [path for path in missing if path not in worn]
    _some(found, BLOCKER, "templates of %s that %s lacks" % (CLASSIC_BASE, source), needed,
          "restore them: this is what visitors look like, and the building of the classic cantina")
    _some(found, GAP, "clothes of %s that %s lacks" % (CLASSIC_BASE, source), worn,
          "restore them, or players do not see them on visitors")
    _some(found, GAP, "templates on the starter list that %s lacks" % source,
          [path for path in starter if path not in has and path not in missing],
          "restore them, or players do not see these objects in scenes")


def _is_shared(path):
    return path.rsplit("/", 1)[-1].startswith("shared_")


def _tables(found, client, server):
    """The server sends checksums, and the client looks them up in a table of its own."""
    clash = [crc for crc in sorted(set(client) & set(server)) if client[crc] != server[crc]]
    _some(found, BLOCKER, "checksums that mean another template to the client than to the server",
          ["%#010x (%s, not %s)" % (crc, client[crc], server[crc]) for crc in clash],
          "build both tables from one list of templates")
    # The server knows its own templates as well, which no client ever hears of.
    lacks = sorted(path for crc, path in server.items()
                   if crc not in client and _is_shared(path))
    _some(found, GAP, "shared templates of the server that the client's table lacks", lacks,
          "ship the server's misc/object_template_crc_string_table.iff with the client")
    if not clash and not lacks:
        found.add(READY, "client", "the template tables of server and client agree")


def _some(found, level, what, items, todo):
    if items:
        found.add(level, "client", "%d %s: %s" % (len(items), what, _list(items)), todo)


def _list(items, most=8):
    more = len(items) - most
    return ", ".join(items[:most]) + (" and %d more" % more if more > 0 else "")


def load_client_files(path):
    """Reads what `shared-core scene client-files` writes."""
    with open(path, encoding="utf-8") as source:
        try:
            files = json.load(source)
            worlds, templates = dict(files["worlds"]), list(files["templates"])
        except (KeyError, TypeError, ValueError):
            raise ProfileError("%s is not a list from `shared-core scene client-files`" % path)
    old = [name for name in worlds if not name.startswith(WORLD)]
    if old:
        raise ProfileError("%s names a world %s, not %s<name>.v1: make the list again" % (path, old[0], WORLD))
    return {"worlds": worlds, "templates": {_normalized(template) for template in templates}}


def _normalized(path):
    return path.replace("\\", "/").lower()


# ------------------------------------------------------------------ Template tables


def _crc_table():
    table = []
    for index in range(256):
        crc = index << 24
        for _ in range(8):
            crc = ((crc << 1) ^ 0x04C11DB7 if crc & 0x80000000 else crc << 1) & 0xFFFFFFFF
        table.append(crc)
    return table


_CRC = _crc_table()


def template_crc(path):
    """The checksum that stands for a template on the wire, as `Crc::calculate` has it."""
    crc = 0xFFFFFFFF
    for byte in path.encode("latin-1"):
        crc = ((crc << 8) & 0xFFFFFFFF) ^ _CRC[(crc >> 24) ^ byte]
    return crc ^ 0xFFFFFFFF


def load_template_table(path):
    """Reads an `object_template_crc_string_table.iff` as `{checksum: template}`."""
    with open(path, "rb") as source:
        data = source.read()
    try:
        return _template_table(data)
    except (ValueError, struct.error) as error:
        raise ProfileError("%s is no template table that clients can read: %s" % (path, error))


def _template_table(data):
    body = _form(_form(data, b"CSTB"), b"0000")
    chunks = []
    at = 0
    while at < len(body):
        tag, length = struct.unpack_from(">4sI", body, at)
        content = body[at + 8:at + 8 + length]
        if len(content) != length:
            raise ValueError("it is cut off")
        chunks.append((tag, content))
        at += 8 + length
    if [tag for tag, _ in chunks] != [b"DATA", b"CRCT", b"STRT", b"STNG"]:
        raise ValueError("its chunks are not DATA, CRCT, STRT and STNG")
    count = struct.unpack("<I", chunks[0][1])[0]
    checksums = struct.unpack("<%dI" % count, chunks[1][1])
    offsets = struct.unpack("<%dI" % count, chunks[2][1])
    names = chunks[3][1]
    if any(left >= right for left, right in zip(checksums, checksums[1:])):
        raise ValueError("its checksums are not in increasing order, so clients do not find them")
    found = {}
    for checksum, offset in zip(checksums, offsets):
        name = names[offset:names.index(b"\0", offset)].decode("latin-1")
        if template_crc(name) != checksum:
            raise ValueError("%s has the checksum %#010x and not its own, %#010x"
                             % (name, checksum, template_crc(name)))
        found[checksum] = name
    return found


def _form(data, name):
    if data[:4] != b"FORM" or data[8:12] != name:
        raise ValueError("it has no FORM %s" % name.decode())
    end = 8 + struct.unpack_from(">I", data, 4)[0]
    if end > len(data):
        raise ValueError("it is cut off")
    return data[12:end]


# ------------------------------------------------------------------ The next steps


def next_steps(findings, galaxy, engine, supports):
    """What to do first, in order."""
    blockers = [entry for entry in findings if entry["level"] == BLOCKER]
    others = [entry for entry in blockers if SPATIAL not in entry["what"]]
    steps = []
    if others:
        steps.append("Fix the %d blockers above that are not about a capability." % len(others))
    if SPATIAL not in supports:
        steps += [
            "Bring a client into a Space of your own node. %s Then add `--supports %s` to this report."
            % (FIRST_VISIT[engine], SPATIAL),
        ]
    else:
        ahead = [name for name, _, _ in CAPABILITIES
                 if name not in supports and not (engine == CORE3 and name == FLIGHT)]
        if ahead:
            steps.append("Take on %s next, if the Spaces that your players want need it. "
                         "`shared-core config check` lists what a Space needs." % ahead[0])
        steps.append("Send a Platform's operator the entry for %s with its public keys, as in "
                     "docs/platform-runbook.md#a-galaxy." % galaxy)
    steps.append("docs/joining-as-a-galaxy.md has the whole way.")
    return steps
