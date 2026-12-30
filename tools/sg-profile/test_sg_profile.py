"""Tests of the Galaxy Profile tool, against small made-up trees and, if present, real ones.

The real trees are found through SG_SERVER_REPO and SG_CLIENT_REPO, which default to the checkouts
under ~/Workspace/repos/game.
"""

import contextlib
import copy
import io
import json
import os
import re
import struct
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import sg_profile  # noqa: E402
from sgprofile import ProfileError  # noqa: E402
from sgprofile.cpp import Block, SourceTree, Unresolved, preprocess, strip_comments  # noqa: E402
from sgprofile.diff import CONTENT_GAP, NO_IMPACT, RECOMPILE, SHIM_CHANGE, diff, is_breaking  # noqa: E402
from sgprofile.extract import MESSAGES, extract, read_slots  # noqa: E402
from sgprofile.needs import classic_base, load_template_table, template_crc  # noqa: E402
from sgprofile.parity import constructors  # noqa: E402
from sgprofile.rustcheck import RustSource, check_rust  # noqa: E402
from sgprofile.wiretype import (MISMATCH, NOTE, SAME, compare_names, compare_sequences, flatten,  # noqa: E402
                                parse_type, trace)

CORE_ROOT = os.path.dirname(os.path.dirname(HERE))
GAMES = os.path.join(os.path.expanduser("~"), "Workspace", "repos", "game")
SERVER = os.environ.get("SG_SERVER_REPO", os.path.join(GAMES, "swg-main"))
CLIENT = os.environ.get("SG_CLIENT_REPO", os.path.join(GAMES, "client-tools"))
HAS_SERVER = os.path.isdir(os.path.join(SERVER, "src", "engine"))
HAS_CLIENT = os.path.isdir(os.path.join(CLIENT, "src", "engine"))

SHARED = "src/engine/shared/library/"
OBJECTS = "src/engine/server/library/serverGame/src/shared/object/"
CLIENT_OBJECTS = "src/engine/client/library/clientGame/src/shared/object/"
SWG_OBJECTS = "src/game/server/application/SwgGameServer/src/shared/object/"
GAME_MESSAGES = SHARED + "sharedNetworkMessages/src/shared/"
SLOT_DATA = "dsrc/sku.0/sys.shared/compiled/game/abstract/slot/"

PACKAGE_DATA = """\
ServerObject
TangibleObject ServerObject
CreatureObject TangibleObject
BuildingObject TangibleObject
CellObject ServerObject
IntangibleObject ServerObject
PlayerObject IntangibleObject
end
# owner member package type command
ServerObject m_volume shared int -
ServerObject m_process shared_np uint32 -
ServerObject m_secret server int -
TangibleObject m_condition shared Hitpoints -
CreatureObject m_cash authClientServer int -
CreatureObject m_runSpeed authClientServer_np float -
CreatureObject m_skillMods authClientServer_np SkillMods -
CreatureObject m_level shared_np int16 -
PlayerObject m_food parentClient int -
PlayerObject m_friends firstParentAuthClientServer_np strings -
end
"""
MEMBERS = {
    "ServerObject": ("", "Archive::AutoDeltaVariable<int> m_volume; Archive::AutoDeltaVariable<uint32> m_process;"
                         "Archive::AutoDeltaVariable<int> m_secret;"),
    "TangibleObject": ("ServerObject", "Archive::AutoDeltaVariable<Hitpoints> m_condition;"),
    "CreatureObject": ("TangibleObject",
                       "typedef std::map<std::string, int> Unused;\n"
                       "Archive::AutoDeltaVariable<int> m_cash; Archive::AutoDeltaVariable<float> m_runSpeed;"
                       "Archive::AutoDeltaMap<std::string, std::pair<int, int> > m_skillMods;"
                       "Archive::AutoDeltaVariable<int16> m_level;"),
    "BuildingObject": ("TangibleObject", ""),
    "CellObject": ("ServerObject", ""),
    "IntangibleObject": ("ServerObject", ""),
    "PlayerObject": ("IntangibleObject",
                     "Archive::AutoDeltaVariable<int> m_food; Archive::AutoDeltaVector<std::string> m_friends;"),
}
SLOTS = """\
#define DEFINE_ANYTHING_SLOT(name) \\
    chunk "DATA" { cstring name }
DEFINE_ANYTHING_SLOT("anythingNoMod1")
DEFINE_ANYTHING_SLOT("anythingNoMod2")
DEFINE_ANYTHING_SLOT("anythingCanMod1")
DEFINE_ANYTHING_SLOT("anythingCanMod2")
// DEFINE_ANYTHING_SLOT("retired")
DEFINE_INVISIBLE_SLOT("ghost")
DEFINE_VISIBLE_SLOT("chest1")
DEFINE_VISIBLE_SLOT("chest2")
DEFINE_VISIBLE_SLOT("pants1")
DEFINE_VISIBLE_SLOT("shoes")
DEFINE_VISIBLE_SLOT("ring_l")
DEFINE_VISIBLE_SLOT("ring_r")
"""


def arrangement(*options):
    chunks = "".join('chunk "ARG " { %s }\n' % " ".join('cstring "%s"' % slot for slot in option)
                     for option in options)
    return 'form "ARGD" { form "0000" { %s } }\n' % chunks


def galaxy(hitpoints="int64", properties="Archive::AutoDeltaVector<Unicode::String>"):
    """The files of a small Origin Galaxy."""
    files = {
        "src/engine/server/library/codegen/package_data.txt": PACKAGE_DATA,
        SHARED + "sharedFoundationTypes/src/shared/FoundationTypes.h":
            "typedef signed long long int int64;\ntypedef unsigned long uint32;\n"
            "typedef signed short int int16;\ntypedef %s Hitpoints;\n" % hitpoints,
        SHARED + "sharedGame/src/shared/core/Attributes.def":
            "namespace Attributes { const int NumberOfAttributes = 13; }\n",
        SHARED + "sharedFoundation/src/shared/GameControllerMessage.def":
            "enum GameControllerMessage {\nCM_nothing,\nCM_netUpdateTransform = 0x71,\n"
            "CM_setPosture = 305,\nCM_next\n};\n",
        SHARED + "sharedNetwork/src/shared/ConfigSharedNetwork.cpp":
            "void f() { KEY_INT(crcBytes, 2); KEY_INT (maxRawPacketSize, 496);"
            " KEY_INT(reliableOverflowBytes, 2 * 1024 * 1024); }\n",
        GAME_MESSAGES + "common/GameNetworkMessage.cpp":
            'std::string const GameNetworkMessage::NetworkVersionId = "4.1.0.0";\n',
        GAME_MESSAGES + "common/GameNetworkMessage.h":
            "class GameNetworkMessage : public AutoByteStream { Archive::AutoVariable<uint32> cmd; };\n",
        GAME_MESSAGES + "common/BaselinesMessage.h":
            "class BaselinesMessage : public GameNetworkMessage {\npublic:\n"
            "BaselinesMessage(Archive::ReadIterator & source);\n"
            "enum { BASELINES_CLIENT_ONLY, BASELINES_CLIENT_SERVER, BASELINES_SERVER, BASELINES_SHARED,"
            " BASELINES_CLIENT_SERVER_NP, BASELINES_SERVER_NP, BASELINES_SHARED_NP, BASELINES_UI,"
            " BASELINES_FIRST_PARENT_CLIENT_SERVER, BASELINES_FIRST_PARENT_CLIENT_SERVER_NP };\n"
            "private: Archive::AutoVariable<Archive::ByteStream> package; };\n",
        GAME_MESSAGES + "common/BaselinesMessage.cpp":
            "BaselinesMessage::BaselinesMessage(Archive::ReadIterator & source) { addVariable(package); }\n",
        GAME_MESSAGES + "clientGameServer/SuiEventNotification.h":
            "class SuiEventNotification : public GameNetworkMessage {\n"
            "Archive::AutoVariable<int> m_pageId;\n%s m_subscribedProperties; };\n" % properties,
        GAME_MESSAGES + "clientGameServer/SuiEventNotification.cpp":
            "SuiEventNotification::SuiEventNotification(Archive::ReadIterator & source) :\n"
            "GameNetworkMessage(source), m_pageId(0) {\n"
            "AutoByteStream::addVariable(m_pageId);\naddVariable( m_subscribedProperties );\n}\n",
        SWG_OBJECTS + "SwgPlayerObject.h":
            "class SwgPlayerObject : public PlayerObject { Archive::AutoDeltaVariable<int> m_jediState; };\n",
        SWG_OBJECTS + "SwgPlayerObject.cpp":
            "SwgPlayerObject::SwgPlayerObject() : PlayerObject() {\n"
            "// addSharedVariable(m_retired);\n"
            "addFirstParentAuthClientServerVariable_np(m_jediState); }\n",
        SWG_OBJECTS + "SwgCreatureObject.h": "class SwgCreatureObject : public CreatureObject { int m_x; };\n",
        SWG_OBJECTS + "SwgCreatureObject.cpp": "SwgCreatureObject::SwgCreatureObject() { }\n",
        SLOT_DATA + "slot_definition/slot_definitions.mif": SLOTS,
        SLOT_DATA + "arrangement/arrangement_player_object.mif": arrangement(["ghost"]),
        SLOT_DATA + "arrangement/wearables/shirt.mif": arrangement(["chest1"]),
        SLOT_DATA + "arrangement/wearables/pants.mif": arrangement(["pants1"]),
        SLOT_DATA + "arrangement/wearables/shoe.mif": arrangement(["shoes"]),
        SLOT_DATA + "arrangement/wearables/jacket_longsleeve.mif": arrangement(["chest2"]),
        SLOT_DATA + "arrangement/wearables/robe_longsleeve.mif": arrangement(["chest2"]),
        SLOT_DATA + "arrangement/wearables/ring_either.mif": arrangement(["ring_l"], ["ring_r"]),
    }
    for name, (base, members) in MEMBERS.items():
        files[OBJECTS + name + ".h"] = "class %s%s { %s };\n" % (name, base and " : public " + base, members)
        files[OBJECTS + name + ".cpp"] = "%s::%s() { }\n" % (name, name)
    return files


def client_galaxy(hitpoints="int64", **classes):
    """The files of the client that belongs to `galaxy`."""
    chain = dict({
        "ClientObject": ("", "addSharedVariable(m_volume); addSharedVariable_np(m_process);",
                         "Archive::AutoDeltaVariable<int> m_volume; Archive::AutoDeltaVariable<uint32> m_process;"),
        "TangibleObject": ("ClientObject", "addSharedVariable(m_condition);", MEMBERS["TangibleObject"][1]),
        "CreatureObject": ("TangibleObject", "addClientServerVariable(m_cash);"
                           "addClientServerVariable_np(m_runSpeed); addClientServerVariable_np(m_skillMods);"
                           "addSharedVariable_np(m_level);", MEMBERS["CreatureObject"][1]),
        "BuildingObject": ("TangibleObject", "", ""),
        "CellObject": ("ClientObject", "", ""),
        "IntangibleObject": ("ClientObject", "", ""),
        "PlayerObject": ("IntangibleObject", "addFirstParentClientServerVariable(m_food);"
                         "addFirstParentClientServerVariable_np(m_friends);"
                         "addFirstParentClientServerVariable_np(m_jediState);",
                         MEMBERS["PlayerObject"][1] + "Archive::AutoDeltaVariable<int> m_jediState;"),
    }, **classes)
    files = {path: text for path, text in galaxy(hitpoints).items() if "/server/" not in path}
    for name, (base, calls, members) in chain.items():
        files[CLIENT_OBJECTS + name + ".h"] = "class %s%s { %s };\n" % (
            name, base and " : public " + base, members)
        files[CLIENT_OBJECTS + name + ".cpp"] = "%s::%s() { %s }\n" % (name, name, calls)
    return files


def scene(coordinates="xyz", ids=("m_networkId", "m_containerId")):
    """Two messages for `galaxy`: one with a vector, one with two object ids."""
    files = {
        SHARED + "sharedMath/src/shared/Vector.h": "class Vector { public: float x; float y; float z; };\n",
        SHARED + "sharedMathArchive/src/shared/VectorArchive.h":
            "inline void put(ByteStream & target, const Vector & source) { %s }\n"
            % " ".join("put(target, source.%s);" % axis for axis in coordinates),
        SHARED + "sharedObject/src/shared/NetworkId.h":
            "class NetworkId { public: int64 getValue() const; };\n"
            "inline void put(ByteStream & target, const NetworkId & source) { put(target, source.getValue()); }\n",
    }
    for name, members in (("CmdStartScene", [("Vector", "startPosition")]),
                          ("UpdateContainmentMessage", [("NetworkId", name) for name in ids])):
        files[GAME_MESSAGES + "common/%s.h" % name] = "class %s : public GameNetworkMessage { %s };\n" % (
            name, " ".join("Archive::AutoVariable<%s> %s;" % member for member in members))
        files[GAME_MESSAGES + "common/%s.cpp" % name] = "%s::%s(Archive::ReadIterator & source) { %s }\n" % (
            name, name, " ".join("addVariable(%s);" % member for _, member in members))
    return files


def notification(sends=("m_pageId", "m_subscribedEventIndex", "m_subscribedProperties")):
    """`SuiEventNotification` for `galaxy`, with a constructor that sends the given members."""
    receives = ("m_pageId", "m_subscribedEventIndex", "m_subscribedProperties")
    path = GAME_MESSAGES + "clientGameServer/SuiEventNotification"
    return {
        path + ".h": "class SuiEventNotification : public GameNetworkMessage {\n"
                     "Archive::AutoVariable<int> m_pageId; Archive::AutoVariable<int> m_subscribedEventIndex;\n"
                     "Archive::AutoVariable<int> m_other;\n"
                     "Archive::AutoDeltaVector<Unicode::String> m_subscribedProperties; };\n",
        path + ".cpp": "".join(
            "SuiEventNotification::SuiEventNotification(%s) { %s }\n" % (
                parameters, " ".join("addVariable(%s);" % member for member in members))
            for parameters, members in (("int page, int event", sends), ("Archive::ReadIterator & source", receives))),
    }


def raw_type(member, size="sizeof(source.value)", address="&source.value", constants=""):
    """A type `Raw` that `galaxy` archives with a raw copy of `size` bytes."""
    return {SHARED + "sharedGame/src/shared/Raw.h":
            "class Raw { public: %s %s };\ninline void put(ByteStream & target, const Raw & source)"
            " { target.put(%s, %s); }\n" % (constants, member, address, size)}


class Temporary(unittest.TestCase):
    def tree(self, files):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        for name, text in files.items():
            path = os.path.join(directory.name, *name.split("/"))
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as out:
                out.write(text)
        return directory.name

    def save(self, profile):
        root = self.tree({"profile.json": json.dumps(profile)})
        return os.path.join(root, "profile.json")

    def run_tool(self, *arguments):
        out, errors = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(errors):
            status = sg_profile.main(list(arguments))
        return status, out.getvalue(), errors.getvalue()

    def galaxy_profile(self, client=None, extra=None, **changes):
        """A profile without the entries that the small tree leaves unresolved."""
        profile = extract(self.tree(dict(galaxy(**changes), **extra or {})), client and self.tree(client))
        profile["unresolved"] = []
        return profile

    def drifted_clients(self):
        """Profiles whose client alone narrows `m_condition`, with and without a parity check that knows."""
        extracted = self.galaxy_profile(client=client_galaxy(hitpoints="int"))
        edited = self.galaxy_profile(client=client_galaxy())
        for package in ("TANO3", "CREO3", "BUIO3"):
            field = edited["baselines"][package]["client"][1]
            field.update(wire_type="i32", resolved_type="AutoDeltaVariable<int>")
        return extracted, edited


def impacts(differences):
    return {entry["where"]: entry["impact"] for entry in differences}


class WireTypes(unittest.TestCase):
    def test_parses_multi_word_and_nested_types(self):
        self.assertEqual(str(parse_type("const unsigned long int &")), "unsigned long")
        self.assertEqual(str(parse_type("std::map<int,std::pair<bool, float> >")),
                         "std::map<int, std::pair<bool, float>>")

    def test_a_delta_vector_differs_from_an_array(self):
        self.assertEqual(compare_sequences(flatten("AutoDeltaVector<unicode>", {}),
                                           flatten("AutoArray<unicode>", {})), MISMATCH)
        self.assertEqual(compare_sequences(flatten("vector<unicode>", {}),
                                           flatten("AutoArray<unicode>", {})), SAME)

    def test_width_matters_and_signedness_is_noted(self):
        self.assertEqual(compare_sequences(["i32"], ["i64"]), MISMATCH)
        self.assertEqual(compare_sequences(["i32"], ["f32"]), MISMATCH)
        self.assertEqual(compare_sequences(["i32"], ["u32"]), NOTE)
        self.assertEqual(compare_sequences(["oid"], ["u64"]), SAME)

    def test_structs_and_pairs_leave_no_trace(self):
        structs = {"Point": {"fields": [{"name": n, "wire_type": "f32"} for n in "xyz"]}}
        self.assertEqual(flatten("pair<Point, bool>", structs), ["f32", "f32", "f32", "bool"])

    def names(self, left, right, wire="Point"):
        def structs(members):
            return {"Point": {"fields": [{"name": n, "wire_type": "f32"} for n in members]},
                    "Pose": {"fields": [{"name": "at", "wire_type": "Point"}]}}
        return compare_names(trace(wire, structs(left)), trace(wire, structs(right)))

    def test_members_that_trade_places_are_told_from_renamed_ones(self):
        for wire in ("Point", "Pose", "vector<Point>", "AutoDeltaMap<string, pair<Pose, bool>>"):
            self.assertEqual(self.names("xyz", "xyz", wire), SAME)
            self.assertEqual(self.names("xyz", "yxz", wire), MISMATCH)
            self.assertEqual(self.names("xyz", ["x", "m_y", "getZ"], wire), SAME)
            self.assertEqual(self.names("xyz", "xyw", wire), NOTE)

    def test_a_struct_that_replaces_its_members_keeps_their_order(self):
        flat = {"Flat": {"fields": [{"name": n, "wire_type": "f32"} for n in ("m_x", "m_y")]}}
        for members, expected in (("xy", SAME), ("yx", MISMATCH)):
            nested = {"Point": {"fields": [{"name": n, "wire_type": "f32"} for n in members]},
                      "Flat": {"fields": [{"name": "m_at", "wire_type": "Point"}]}}
            self.assertEqual(compare_names(trace("Flat", flat), trace("Flat", nested)), expected)


class Cpp(Temporary):
    def test_comments_and_inactive_branches_are_dropped(self):
        text = preprocess(strip_comments('a; // b\n/* c */\n#ifdef WIN32\nd;\n#else\ne = "//";\n#endif\n'),
                          {"WIN32": False})
        self.assertEqual(text.split(), ["a;", "e", "=", '"//";'])

    def test_only_one_branch_of_a_chain_is_kept(self):
        chain = "#ifdef WIN32\nwindows;\n#elif %s\nlinux;\n#else\nfallback;\n#endif\nend;"
        for condition in ("__linux__", "defined(__linux__)", "defined linux && !defined(_WIN32)", "1"):
            for windows, kept in ((True, "windows;"), (False, "linux;")):
                text = preprocess(chain % condition, {"WIN32": windows})
                self.assertEqual(text.split(), [kept, "end;"], condition)
                self.assertEqual(text.count("\n"), 7)
        self.assertEqual(preprocess(chain % "0", {"WIN32": False}).split(), ["fallback;", "end;"])

    def test_a_later_branch_does_not_reopen_a_chain(self):
        text = "#if 1\na;\n#elif 1\nb;\n#elif FEATURE\nc;\n#else\nd;\n#endif"
        self.assertEqual(preprocess(text, {}).split(), ["a;"])
        text = "#if 0\n#if 1\na;\n#elif FEATURE\nb;\n#endif\n#endif"
        self.assertEqual(preprocess(text, {}).split(), [])

    def test_undecided_branches_stay_in_a_well_formed_chain(self):
        text = preprocess("#ifdef WIN32\na;\n#elif FEATURE > 2\nb;\n#elif 0\nc;\n#else\nd;\n#endif", {"WIN32": False})
        self.assertEqual([line for line in text.split("\n") if line],
                         ["#if FEATURE > 2", "b;", "#else", "d;", "#endif"])
        text = preprocess("#if FEATURE\na;\n#elif 1\nb;\n#else\nc;\n#endif", {})
        self.assertEqual([line for line in text.split("\n") if line],
                         ["#if FEATURE", "a;", "#elif 1", "b;", "#endif"])

    def test_block_knows_which_declarations_are_conditional(self):
        block = Block("X", "public:\n#if FEATURE\nint m_a;\n#elif OTHER\nshort m_a;\n#endif\nint m_b;", [], "x.h")
        block.settled("m_b")
        with self.assertRaises(Unresolved):
            block.settled("m_a")

    def test_block_reads_members_typedefs_and_getters(self):
        block = Block("X", "public: typedef std::vector<int> Ints; Ints const & getInts() const;\n"
                           "private: int m_a, m_b; Archive::AutoArray<Ints> m_c;", [], "x.h")
        self.assertEqual(set(block.members), {"m_a", "m_b", "m_c"})
        self.assertIn("Ints", block.typedefs)
        self.assertIn("getInts", block.getters)

    def test_block_keeps_the_extents_of_arrays(self):
        block = Block("X", "int m_a[2], m_b, *m_c[0x2u * 2]; float m_d [2][3] = { 0 }; int m_e[SIZE]; int m_f[];"
                           "int m_g[0];", [], "x.h")
        self.assertEqual([block.members[name] for name in ("m_a", "m_b", "m_c", "m_d")],
                         ["int", "int", "int*", "float"])
        self.assertEqual([block.extents(name) for name in ("m_a", "m_b", "m_c", "m_d")], [[2], [], [4], [2, 3]])
        for name in ("m_e", "m_f", "m_g"):
            with self.assertRaises(Unresolved):
                block.extents(name)

    def test_a_directory_without_sources_is_refused(self):
        with self.assertRaises(ProfileError):
            SourceTree(self.tree({"README": ""}))

    def test_an_ambiguous_typedef_is_unresolved(self):
        tree = SourceTree(self.tree({
            SHARED + "a/src/shared/A.h": "typedef int Money;\n",
            SHARED + "b/src/shared/B.h": "typedef float Money;\n",
        }))
        with self.assertRaises(Unresolved):
            tree.expand(parse_type("Money"), None)


class Extraction(Temporary):
    def names(self, profile, package):
        return [field["name"] for field in profile["baselines"][package]["server"]]

    def test_packages_start_with_inherited_fields(self):
        profile = self.galaxy_profile()
        self.assertEqual(self.names(profile, "TANO3"), ["m_volume", "m_condition"])
        self.assertEqual(self.names(profile, "CREO3"), ["m_volume", "m_condition"])
        self.assertEqual(self.names(profile, "CREO4"), ["m_runSpeed", "m_skillMods"])
        self.assertEqual(self.names(profile, "PLAY8"), ["m_food"])
        self.assertNotIn("m_secret", json.dumps(profile["baselines"]))

    def test_game_layer_registrations_follow_generated_ones(self):
        profile = self.galaxy_profile()
        self.assertEqual(self.names(profile, "PLAY9"), ["m_friends", "m_jediState"])
        self.assertEqual(profile["baselines"]["PLAY9"]["server"][1]["declared_by"], "SwgPlayerObject")

    def test_typedefs_are_resolved_to_their_width(self):
        for hitpoints, wire, resolved in (("int64", "i64", "long long"), ("int", "i32", "int")):
            field = self.galaxy_profile(hitpoints=hitpoints)["baselines"]["TANO3"]["server"][1]
            self.assertEqual(field["cpp_type"], "Archive::AutoDeltaVariable<Hitpoints>")
            self.assertEqual(field["resolved_type"], "AutoDeltaVariable<%s>" % resolved)
            self.assertEqual(field["wire_type"], wire)

    def test_containers_are_told_apart(self):
        for container in ("AutoDeltaVector", "AutoArray"):
            profile = self.galaxy_profile(properties="Archive::%s<Unicode::String>" % container)
            message = profile["messages"]["SuiEventNotification"]
            self.assertEqual(message["fields"][1]["container"], container)
            self.assertEqual(message["fields"][1]["wire_type"], container + "<unicode>")
            self.assertEqual(message["operand_count"], 3)

    def test_constants(self):
        profile = extract(self.tree(galaxy()))
        self.assertEqual(profile["network_version_id"], "4.1.0.0")
        self.assertEqual(profile["attributes_count"], 13)
        self.assertEqual(profile["network_defaults"]["reliableOverflowBytes"], 2097152)
        self.assertEqual(profile["controller_messages"], {"CM_netUpdateTransform": 0x71, "CM_setPosture": 0x131})

    def unresolved(self, files):
        return {entry["where"]: entry["error"] for entry in extract(self.tree(files))["unresolved"]}

    def test_what_is_missing_is_unresolved(self):
        found = self.unresolved(galaxy())
        absent = set(MESSAGES) - {"BaselinesMessage", "SuiEventNotification"}
        self.assertEqual({where for where in found if where.startswith("server messages.")},
                         {"server messages." + name for name in absent})
        self.assertIn("network_defaults.noDataTimeout", found)
        self.assertIn("controller_messages.CM_teleportAck", found)

    def test_an_unknown_member_type_is_unresolved(self):
        self.assertIn("server TANO3.m_condition", self.unresolved(galaxy(hitpoints="Mystery")))

    def test_an_undeclared_member_is_unresolved(self):
        files = galaxy()
        path = "src/engine/server/library/codegen/package_data.txt"
        files[path] = files[path].replace("TangibleObject m_condition", "TangibleObject m_renamed")
        self.assertIn("server TANO3.m_renamed", self.unresolved(files))

    def test_an_unknown_package_is_unresolved(self):
        files = galaxy()
        path = "src/engine/server/library/codegen/package_data.txt"
        files[path] = files[path].replace("m_cash authClientServer int", "m_cash somewhereElse int")
        self.assertIn("package_data.txt", self.unresolved(files))

    def test_registrations_that_may_not_run_are_unresolved(self):
        where = "server SwgPlayerObject::SwgPlayerObject"
        call = "addFirstParentAuthClientServerVariable_np(m_jediState);"
        for replacement in ("if (x) { %s }" % call, "\n#if FEATURE\n%s\n#endif\n" % call,
                            "addFirstParentAuthClientServerVariable_np(states[0]);"):
            files = galaxy()
            files[SWG_OBJECTS + "SwgPlayerObject.cpp"] = files[SWG_OBJECTS + "SwgPlayerObject.cpp"].replace(
                call, replacement)
            self.assertIn(where, self.unresolved(files), replacement)

    def test_the_client_is_compared_with_the_server(self):
        files = client_galaxy(hitpoints="int", CreatureObject=(
            "TangibleObject", "addClientServerVariable(m_cash);"
            "addClientServerVariable_np(*m_skillMods); addClientServerVariable_np(m_runSpeed);"
            "addSharedVariable_np(m_level);",
            MEMBERS["CreatureObject"][1].replace(" m_skillMods", " * m_skillMods")), PlayerObject=(
            "IntangibleObject", "addFirstParentClientServerVariable(m_food);"
            "addFirstParentClientServerVariable_np(m_friends);", MEMBERS["PlayerObject"][1]))
        parity = extract(self.tree(galaxy()), self.tree(files))["server_client_parity"]
        problems = {(entry["where"], entry["problem"]) for entry in parity["mismatches"]}
        self.assertEqual(parity["status"], "mismatch")
        self.assertIn(("TANO3[1].m_condition", "type"), problems)
        self.assertIn(("CREO4[0]", "order"), problems)
        self.assertIn(("PLAY9", "field count"), problems)
        self.assertIn(("PLAY9.m_jediState", "missing on client"), problems)
        self.assertNotIn("CREO1", {where for where, _ in problems})

    CHAIN = "\n#ifdef WIN32\n%s\n#elif {}\n%s\n#else\n%s\n#endif\n"

    def with_condition(self, condition, declaration="Archive::AutoDeltaVariable<%s> m_condition;"):
        """A galaxy that declares `m_condition` once for each of three platforms."""
        files = galaxy()
        files[OBJECTS + "TangibleObject.h"] = "class TangibleObject : public ServerObject {\npublic:%s};\n" % (
            self.CHAIN.format(condition) % tuple(declaration % kind for kind in ("int16", "int64", "int")))
        return files

    def test_the_active_branch_of_a_chain_declares_a_member(self):
        fields = extract(self.tree(self.with_condition("__linux__")))["baselines"]["TANO3"]["server"]
        self.assertEqual(fields[1]["wire_type"], "i64")

    def test_an_undecided_chain_is_unresolved(self):
        self.assertIn("unknown preprocessor condition",
                      self.unresolved(self.with_condition("FEATURE"))["server TANO3.m_condition"])
        files = galaxy()
        path = SHARED + "sharedFoundationTypes/src/shared/FoundationTypes.h"
        files[path] = files[path].replace(
            "typedef int64 Hitpoints;", self.CHAIN.format("FEATURE") % (("typedef int64 Hitpoints;",) * 3))
        self.assertIn("server TANO3.m_condition", self.unresolved(files))

    def test_an_undecided_chain_in_a_put_is_unresolved(self):
        files = dict(galaxy(hitpoints="Vector"), **scene())
        path = SHARED + "sharedMathArchive/src/shared/VectorArchive.h"
        self.assertNotIn("server TANO3.m_condition", self.unresolved(files))
        files[path] = files[path].replace(
            "put(target, source.y);", self.CHAIN.format("FEATURE") % (("put(target, source.y);",) * 3))
        self.assertIn("server TANO3.m_condition", self.unresolved(files))

    def test_an_undecided_chain_around_a_definition_is_unresolved(self):
        for path, where in ((SWG_OBJECTS + "SwgPlayerObject.cpp", "server SwgPlayerObject::SwgPlayerObject"),
                            (GAME_MESSAGES + "clientGameServer/SuiEventNotification.cpp",
                             "server messages.SuiEventNotification"),
                            (GAME_MESSAGES + "clientGameServer/SuiEventNotification.h",
                             "server messages.SuiEventNotification"),
                            (SHARED + "sharedNetwork/src/shared/ConfigSharedNetwork.cpp",
                             "network_defaults.crcBytes")):
            files = galaxy()
            files[path] = "#if FEATURE\n%s#endif\n" % files[path]
            self.assertIn("unknown preprocessor condition", self.unresolved(files)[where])

    def test_an_undecided_class_or_constant_stops_the_tool(self):
        for path in (OBJECTS + "TangibleObject.h", GAME_MESSAGES + "common/GameNetworkMessage.cpp",
                     SHARED + "sharedFoundation/src/shared/GameControllerMessage.def"):
            files = dict(galaxy(), **{path: "#if FEATURE\n%s#endif\n" % galaxy()[path]})
            out = os.path.join(self.tree({}), "profile.json")
            status, _, errors = self.run_tool("extract", "--server", self.tree(files), "--out", out)
            self.assertEqual(status, 2)
            self.assertIn("unknown preprocessor condition", errors)

    def raw_put(self, size, member="int value;", address="&source.value"):
        """Extracts a `m_condition` whose type is archived with a raw copy of `size` bytes."""
        profile = extract(self.tree(dict(galaxy(hitpoints="Raw"), **raw_type(member, size, address))))
        return profile["baselines"]["TANO3"]["server"][1]["wire_type"]

    def test_a_raw_put_writes_as_many_bytes_as_it_says(self):
        for size, member, wire in (("4", "int value;", "i32"), ("2", "int value;", "i16"),
                                   ("1", "uint32 value;", "u8"), ("0x2u", "int value;", "i16"),
                                   ("sizeof(source.value)", "float value;", "f32"),
                                   ("sizeof(int16)", "int value;", "i16")):
            self.assertEqual(self.raw_put(size, member), wire, size)

    def test_a_raw_put_that_does_not_fit_its_value_is_unresolved(self):
        for size, member in (("8", "int value;"), ("3", "int value;"), ("2", "float value;"),
                             ("LENGTH", "int value;"), ("sizeof(source.other)", "int value;"),
                             ("4", "std::string value;")):
            self.assertEqual(self.raw_put(size, member), "unresolved", size)

    def test_a_raw_put_of_an_array_writes_every_element(self):
        pair = "tuple<i64, i64>"
        for size, member, address, wire in (
                ("sizeof(source.value)", "int64 value[2];", "&source.value", pair),
                ("sizeof(source.value)", "int64 value[2];", "source.value", pair),
                ("16", "int64 value[2];", "source.value", pair),
                ("16", "int64 other, value[1 + 1];", "source.value", pair),
                ("sizeof(source.value)", "int16 value[2][2];", "source.value",
                 "tuple<tuple<i16, i16>, tuple<i16, i16>>"),
                ("sizeof(source.value)", "int64 value[1];", "source.value", "tuple<i64>")):
            self.assertEqual(self.raw_put(size, member, address), wire, (size, member))

    def test_a_raw_put_that_does_not_fit_its_array_is_unresolved(self):
        for size, member in (("8", "int64 value[2];"), ("sizeof(int64)", "int64 value[2];"),
                             ("sizeof(source.value)", "std::string value[2];"),
                             ("sizeof(source.value)", "int64 value[];"),
                             ("sizeof(source.value)", "int64 value[0];"), ("16", "int64 value[LENGTH];")):
            self.assertEqual(self.raw_put(size, member), "unresolved", (size, member))

    def test_an_array_put_as_one_value_is_unresolved(self):
        files = dict(galaxy(hitpoints="Raw"), **raw_type("int64 value[2];"))
        path = SHARED + "sharedGame/src/shared/Raw.h"
        files[path] = files[path].replace("target.put(&source.value, sizeof(source.value))",
                                          "put(target, source.value)")
        self.assertIn("is an array", self.unresolved(files)["server TANO3.m_condition"])

    def test_an_undecidable_array_extent_fails_the_extraction(self):
        files = dict(galaxy(hitpoints="Raw"), **raw_type("int64 value[LENGTH];"))
        self.assertIn("extent [LENGTH] of the array Raw::value", self.unresolved(files)["server TANO3.m_condition"])
        out = os.path.join(self.tree({}), "profile.json")
        status, _, errors = self.run_tool("extract", "--server", self.tree(files), "--out", out)
        self.assertEqual(status, 2)
        self.assertIn("unresolved: server TANO3.m_condition: cannot tell the extent", errors)

    def test_c_division_truncates_toward_zero_and_huge_arrays_are_bounded(self):
        self.assertEqual(
            self.raw_put("sizeof(source.value)", "int64 value[4 + (-3 / 2)];", "source.value"),
            "tuple<i64, i64, i64>",
        )
        self.assertEqual(
            self.raw_put("24", "int64 value[4 + (-3 / 2)];", "source.value"),
            "tuple<i64, i64, i64>",
        )
        self.assertEqual(
            self.raw_put("16", "int64 value[4 + (-3 / 2)];", "source.value"),
            "unresolved",
        )
        self.assertEqual(
            self.raw_put("sizeof(source.value)", "int64 value[4 + (-3 % 2u)];", "source.value"),
            "unresolved",
        )
        self.assertEqual(
            self.raw_put("sizeof(source.value)", "int64 value[4 + (-3 / 2u)];", "source.value"),
            "unresolved",
        )
        self.assertEqual(
            self.raw_put("sizeof(source.value)", "int64 value[1000000];", "source.value"),
            "unresolved",
        )

    def test_missing_attribute_enum_value_writes_diagnostic_profile(self):
        path = SHARED + "sharedGame/src/shared/core/Attributes.def"
        files = dict(galaxy(), **{path: "enum Attributes { foo = BASE_COUNT, NumberOfAttributes };\n"})
        out = os.path.join(self.tree({}), "profile.json")
        status, _, errors = self.run_tool("extract", "--server", self.tree(files), "--out", out)
        self.assertEqual(status, 2)
        with open(out, encoding="utf-8") as source:
            profile = json.load(source)
        self.assertIsNone(profile["attributes_count"])
        self.assertIn("attributes_count", {e["where"].replace("server ", "", 1) for e in profile["unresolved"]})
        self.assertIn("NumberOfAttributes", errors)

    def test_an_undecided_constant_still_writes_the_profile(self):
        version = GAME_MESSAGES + "common/GameNetworkMessage.cpp"
        for path, where in ((version, "network_version_id"),
                            (SHARED + "sharedGame/src/shared/core/Attributes.def", "attributes_count"),
                            (SHARED + "sharedFoundation/src/shared/GameControllerMessage.def", "controller_messages")):
            files = dict(galaxy(), **{path: "#if FEATURE\n%s#endif\n" % galaxy()[path]})
            out = os.path.join(self.tree({}), "profile.json")
            status, _, errors = self.run_tool("extract", "--server", self.tree(files), "--out", out)
            self.assertEqual(status, 2)
            with open(out, encoding="utf-8") as source:
                profile = json.load(source)
            self.assertFalse(profile[where])
            self.assertEqual(profile["baselines"]["TANO3"]["server"][1]["wire_type"], "i64")
            found = {entry["where"].replace("server ", "", 1): entry["error"] for entry in profile["unresolved"]}
            self.assertIn("unknown preprocessor condition", found[where])
            self.assertIn("%s: " % where, errors)
            for command in (("diff", out, out), ("check-rust", out, "--core", CORE_ROOT)):
                status, _, errors = self.run_tool(*command)
                self.assertEqual(status, 2)
                self.assertIn("incomplete", errors)

    def test_an_undecided_class_of_the_client_or_package_number_still_writes_the_profile(self):
        path = CLIENT_OBJECTS + "TangibleObject.h"
        files = client_galaxy()
        files[path] = "#if FEATURE\n%s#endif\n" % files[path]
        profile = extract(self.tree(galaxy()), self.tree(files))
        self.assertIn("client TANO", {entry["where"] for entry in profile["unresolved"]})
        path = GAME_MESSAGES + "common/BaselinesMessage.h"
        files = dict(galaxy(), **{path: "#if FEATURE\n%s#endif\n" % galaxy()[path]})
        self.assertIn("server package numbers", self.unresolved(files))

    def test_an_undecided_network_version_of_the_client_still_writes_the_profile(self):
        files = client_galaxy()
        path = GAME_MESSAGES + "common/GameNetworkMessage.cpp"
        files[path] = "#if FEATURE\n%s#endif\n" % files[path]
        profile = extract(self.tree(galaxy()), self.tree(files))
        self.assertIsNone(profile["client"]["network_version_id"])
        self.assertIn("client network_version_id", {entry["where"] for entry in profile["unresolved"]})
        self.assertIn(("network_version_id", "unresolved"), {
            (entry["where"], entry["problem"]) for entry in profile["server_client_parity"]["mismatches"]})

    def test_the_tool_fails_on_unresolved_entries(self):
        out = os.path.join(self.tree({}), "profile.json")
        status, _, errors = self.run_tool("extract", "--server", self.tree(galaxy()), "--out", out)
        self.assertEqual(status, 2)
        self.assertIn("unresolved: server messages.ErrorMessage", errors)
        status, _, errors = self.run_tool("diff", out, out)
        self.assertEqual(status, 2)
        self.assertIn("incomplete", errors)


class Slots(Temporary):
    def test_template_arrangements_follow_the_anything_slots(self):
        root = self.tree(galaxy())
        slots = read_slots(os.path.join(root, "dsrc/sku.0/sys.shared/compiled/game"))
        self.assertEqual(slots["anything_slot_count"], 4)
        self.assertEqual(slots["arrangements"]["arrangement_player_object"], [{"index": 4, "slots": ["ghost"]}])
        self.assertEqual(slots["arrangements"]["wearables/shirt"], [{"index": 4, "slots": ["chest1"]}])
        self.assertEqual([option["index"] for option in slots["arrangements"]["wearables/ring_either"]], [4, 5])


class Diff(Temporary):
    def setUp(self):
        self.profile = self.galaxy_profile()
        self.other = copy.deepcopy(self.profile)

    def test_equal_profiles(self):
        self.assertEqual(diff(self.profile, self.other), [])

    def test_condition_width(self):
        found = diff(self.profile, self.galaxy_profile(hitpoints="int"))
        self.assertEqual(impacts(found), dict.fromkeys(
            ("BUIO3.m_condition", "CREO3.m_condition", "TANO3.m_condition"), RECOMPILE))
        self.assertEqual((found[0]["before"], found[0]["after"]),
                         ("AutoDeltaVariable<long long>", "AutoDeltaVariable<int>"))

    def test_message_container(self):
        other = self.galaxy_profile(properties="Archive::AutoArray<Unicode::String>")
        self.assertEqual(impacts(diff(self.profile, other)),
                         {"SuiEventNotification.m_subscribedProperties": SHIM_CHANGE})

    def test_a_field_that_changes_package_is_one_difference(self):
        packages = self.other["baselines"]
        packages["CREO6"]["server"].insert(1, packages["CREO4"]["server"].pop(0))
        found = diff(self.profile, self.other)
        self.assertEqual([(e["impact"], e["where"], e["change"]) for e in found],
                         [(RECOMPILE, "CREO4.m_runSpeed", "field moved to another package")])

    def test_added_and_reordered_fields(self):
        fields = self.other["baselines"]["PLAY9"]["server"]
        fields.reverse()
        fields.append(dict(fields[0], name="m_new"))
        self.assertEqual(impacts(diff(self.profile, self.other)),
                         {"PLAY9": RECOMPILE, "PLAY9.m_new": RECOMPILE})

    def test_a_renamed_field_has_no_impact(self):
        self.other["baselines"]["CREO1"]["server"][0]["name"] = "m_credits"
        found = diff(self.profile, self.other)
        self.assertEqual(impacts(found), {"CREO1[0]": NO_IMPACT})
        self.assertFalse(is_breaking(found))

    def test_a_struct_layout_change_is_found_through_its_users(self):
        for profile, wire in ((self.profile, "i32"), (self.other, "i64")):
            profile["structs"]["Money"] = {"fields": [{"name": "amount", "wire_type": wire}]}
            profile["baselines"]["CREO1"]["server"][0]["wire_type"] = "Money"
        self.assertEqual(impacts(diff(self.profile, self.other)), {"CREO1.m_cash": RECOMPILE})

    def test_client_only_drift_is_breaking(self):
        proven = self.galaxy_profile(client=client_galaxy())
        self.assertEqual(diff(proven, copy.deepcopy(proven)), [])
        for drifted in self.drifted_clients():
            found = impacts(diff(proven, drifted))
            for package in ("TANO3", "CREO3", "BUIO3"):
                self.assertEqual(found["client %s.m_condition" % package], RECOMPILE)
                self.assertEqual(found["client_parity.%s[1].m_condition" % package], RECOMPILE)
                self.assertNotIn("%s.m_condition" % package, found)
            status, out, _ = self.run_tool("diff", self.save(proven), self.save(drifted), "--fail-on-drift")
            self.assertEqual(status, 1)
            self.assertIn("client TANO3.m_condition: type changed", out)

    def test_drift_on_both_sides_is_one_difference(self):
        found = diff(self.galaxy_profile(client=client_galaxy()),
                     self.galaxy_profile(client=client_galaxy(hitpoints="int"), hitpoints="int"))
        self.assertEqual(set(impacts(found)), {"BUIO3.m_condition", "CREO3.m_condition", "TANO3.m_condition"})

    def test_a_disagreement_of_server_and_client_is_breaking_in_either_profile(self):
        proven = self.galaxy_profile(client=client_galaxy())
        for drifted in self.drifted_clients():
            for before, after in ((proven, drifted), (drifted, proven), (drifted, drifted), (drifted, self.profile)):
                self.assertEqual(impacts(diff(before, after))["client_parity.TANO3[1].m_condition"], RECOMPILE)

    def test_a_missing_client_is_mentioned(self):
        proven = self.save(self.galaxy_profile(client=client_galaxy()))
        self.assertIn("client layouts not compared", self.run_tool("diff", proven, self.save(self.profile))[2])
        self.assertEqual(self.run_tool("diff", proven, proven)[2], "")

    def test_equal_width_members_that_trade_places(self):
        before = self.galaxy_profile(extra=scene())
        found = diff(before, self.galaxy_profile(extra=scene(coordinates="yxz")))
        self.assertEqual([(e["impact"], e["where"], e["before"], e["after"]) for e in found],
                         [(SHIM_CHANGE, "CmdStartScene.startPosition", "x, y, z", "y, x, z")])
        found = diff(before, self.galaxy_profile(extra=scene(ids=("m_containerId", "m_networkId"))))
        self.assertEqual(impacts(found), {"UpdateContainmentMessage": SHIM_CHANGE})

    def test_equal_width_struct_members_of_a_baseline_field(self):
        for profile, axes in ((self.profile, "xyz"), (self.other, "yxz")):
            profile["structs"]["Vector"] = {"fields": [{"name": axis, "wire_type": "f32"} for axis in axes]}
            profile["baselines"]["CREO1"]["server"][0]["wire_type"] = "Vector"
        self.assertEqual(impacts(diff(self.profile, self.other)), {"CREO1.m_cash": RECOMPILE})
        # A rename of the field does not hide what happened within it.
        self.other["baselines"]["CREO1"]["server"][0]["name"] = "m_credits"
        self.assertTrue(is_breaking(diff(self.profile, self.other)))

    def test_a_renamed_struct_member_has_no_impact(self):
        found = diff(self.galaxy_profile(extra=scene()), self.galaxy_profile(extra={
            path: text.replace("float z", "float up").replace("source.z", "source.up")
            for path, text in scene().items()}))
        self.assertEqual(impacts(found), {"CmdStartScene.startPosition": NO_IMPACT})

    def test_what_adapter_code_relies_on(self):
        self.other["network_version_id"] = "4.2.0.0"
        self.other["controller_messages"]["CM_setPosture"] += 1
        self.other["slots"]["anything_slot_count"] = 5
        self.other["slots"]["arrangements"]["wearables/shirt"][0]["slots"].append("ring_l")
        self.assertEqual(impacts(diff(self.profile, self.other)), dict.fromkeys(
            ("network_version_id", "controller_messages.CM_setPosture", "slots.anything_slot_count",
             "arrangements.wearables/shirt"), SHIM_CHANGE))

    def test_only_missing_content_is_a_gap(self):
        self.other["slots"]["slot_names"].remove("chest1")
        del self.other["slots"]["arrangements"]["wearables/shirt"]
        self.other["templates"] = ["object/creature/player/shared_human_male.iff"]
        found = impacts(diff(self.profile, self.other))
        self.assertEqual(found["slots.chest1"], CONTENT_GAP)
        self.assertEqual(found["arrangements.wearables/shirt"], CONTENT_GAP)
        self.assertEqual(set(impacts(diff(self.other, self.profile)).values()), {CONTENT_GAP, NO_IMPACT})

    def test_exit_status(self):
        before = self.save(self.profile)
        after = self.save(self.galaxy_profile(hitpoints="int"))
        self.assertEqual(self.run_tool("diff", before, before, "--fail-on-drift")[0], 0)
        self.assertEqual(self.run_tool("diff", before, after)[0], 0)
        status, out, _ = self.run_tool("diff", before, after, "--fail-on-drift")
        self.assertEqual(status, 1)
        self.assertIn("RECOMPILE: 3", out)

    def test_another_schema_version_is_refused(self):
        self.other["schema_version"] = 99
        self.assertEqual(self.run_tool("diff", self.save(self.profile), self.save(self.other))[0], 2)


WIRE = """\
pub const NETWORK_VERSION_ID: &str = "4.1.0.0";
pub const NUMBER_OF_ATTRIBUTES: usize = 13;
mod id { pub const DATA_TRANSFORM: u32 = 0x71; pub const SET_POSTURE: u32 = 0x131; }
archive_struct! {
    pub struct Private {}
    /// Fields of every object; not `condition: i32`.
    pub struct ObjectShared { pub volume: i32, }
    pub struct ObjectSharedNp { pub process: u32, }
    pub struct SuiEventNotification { pub page_id: i32, pub properties: %(properties)s, }
    pub struct BaselinesMessage { pub package: Vec<u8>, }
}
game_messages! {
    SuiEventNotification = "SuiEventNotification",
}
impl super::GameWire for BaselinesMessage {
    const NAME: &'static str = "BaselinesMessage";
    const MEMBERS: u16 = Self::OWN_FIELDS;
}
baseline_packages! {
    Tano3(TANGIBLE, 3) extends ObjectShared { condition: %(condition)s, }
    Tano6(TANGIBLE, 6) extends ObjectSharedNp {}
    Creo1(CREATURE, 1) extends Private { cash: i32, }
    Creo3(CREATURE, 3) extends Tano3 {}
    Creo4(CREATURE, 4) extends Private { run_speed: f32, skill_mods: %(skill_mods)s, }
    Creo6(CREATURE, 6) extends Tano6 { level: i16, }
    Play3(PLAYER, 3) extends ObjectShared {}
    Play6(PLAYER, 6) extends ObjectSharedNp {}
    Play8(PLAYER, 8) extends Private { food: i32, }
    Play9(PLAYER, 9) extends Private { friends: DeltaVec<String>, jedi_state: i32, }
    BuildingShared(BUILDING, 3) extends Tano3 {}
    BuildingSharedNp(BUILDING, 6) extends Tano6 {}
    CellShared(CELL, 3) extends ObjectShared {}
    CellSharedNp(CELL, 6) extends ObjectSharedNp {}
}
"""


SCENE = """\
pub type Vec3 = [f32; 3];
archive_struct! {
    pub struct CmdStartScene { pub start_position: Vec3, }
    pub struct UpdateContainmentMessage { %s }
}
game_messages! {
    CmdStartScene = "CmdStartScene",
    UpdateContainmentMessage = "UpdateContainmentMessage",
}
"""


def template_table(paths, checksum=template_crc, order=sorted):
    """An `object_template_crc_string_table.iff` with these templates."""
    entries = order((checksum(path), path) for path in paths)
    names, offsets = b"", []
    for _, path in entries:
        offsets.append(len(names))
        names += path.encode() + b"\0"
    count = len(entries)

    def chunk(tag, content):
        return tag + struct.pack(">I", len(content)) + content

    body = (chunk(b"DATA", struct.pack("<I", count))
            + chunk(b"CRCT", struct.pack("<%dI" % count, *[crc for crc, _ in entries]))
            + chunk(b"STRT", struct.pack("<%dI" % count, *offsets)) + chunk(b"STNG", names))
    return chunk(b"FORM", b"CSTB" + chunk(b"FORM", b"0000" + body))


class Needs(Temporary):
    """What the report tells the team of a galaxy that wants to join."""

    SPATIAL = "sg.shared.capability.spatial.v1"

    def setUp(self):
        essential, starter = classic_base(CORE_ROOT)
        self.essential = essential
        self.templates = sorted(set(essential) | set(starter))

    def client_files(self, templates=None, **worlds):
        files = {"worlds": worlds or {"sg.shared.assets.world.naboo.v1": "sha256:" + "0" * 64},
                 "templates": self.templates if templates is None else templates}
        return os.path.join(self.tree({"client-files.json": json.dumps(files)}), "client-files.json")

    def table(self, paths, **how):
        path = os.path.join(self.tree({}), "table.iff")
        with open(path, "wb") as out:
            out.write(template_table(paths, **how))
        return path

    def report(self, *arguments, galaxy="yourgalaxy"):
        status, out, errors = self.run_tool("needs", "--galaxy", galaxy, "--json", *arguments)
        self.assertEqual((status, errors), (0, ""))
        return json.loads(out)

    def found(self, report, level):
        return [entry["what"] for entry in report["findings"] if entry["level"] == level]

    def without(self, name):
        """The path of a template that visitors need, and all others."""
        path = next(path for path in sorted(self.essential) if self.essential[path].startswith(name))
        return path, [other for other in self.templates if other != path]

    def test_a_new_galaxy_hears_that_visits_come_first(self):
        report = self.report()
        (blocker,) = self.found(report, "BLOCKER")
        self.assertTrue(blocker.startswith(self.SPATIAL), blocker)
        self.assertIn("Edge adapter", report["next"][0])
        self.assertTrue(any("must not change anything" in what for what in self.found(report, "CHECK")))

    def test_the_capabilities_are_the_ones_that_the_platform_knows(self):
        with open(os.path.join(CORE_ROOT, "crates/sg-modules/src/lib.rs"), encoding="utf-8") as source:
            known = source.read()
        for entry in self.report()["findings"]:
            if entry["topic"] == "supports":
                name = re.match(r"[a-z0-9_.]+", entry["what"]).group()
                self.assertIn('"%s"' % name, known)

    def test_a_galaxy_with_everything_has_no_gap_left(self):
        report = self.report("--client-files", self.client_files(), *[
            argument for entry in self.report()["findings"] if entry["topic"] == "supports"
            for argument in ("--supports", re.match(r"[a-z0-9_.]+", entry["what"]).group())])
        self.assertEqual(self.found(report, "BLOCKER") + self.found(report, "GAP"), [])
        self.assertIn("docs/platform-runbook.md#a-galaxy", report["next"][0])

    def test_it_ends_with_1_on_a_blocker_only_if_asked(self):
        ask = ("needs", "--galaxy", "yourgalaxy")
        self.assertEqual(self.run_tool(*ask)[0], 0)
        status, out, _ = self.run_tool(*ask, "--fail-on-blocker")
        self.assertEqual(status, 1)
        self.assertIn("\nBLOCKER\n", out)
        self.assertEqual(self.run_tool(*ask, "--fail-on-blocker", "--supports", self.SPATIAL)[0], 0)

    def test_a_missing_species_blocks_and_missing_clothes_do_not(self):
        path, others = self.without("SPECIES")
        report = self.report("--supports", self.SPATIAL, "--client-files", self.client_files(others))
        self.assertIn(path, self.found(report, "BLOCKER")[0])
        path, others = self.without("WEARABLE")
        report = self.report("--supports", self.SPATIAL, "--client-files", self.client_files(others))
        self.assertEqual(self.found(report, "BLOCKER"), [])
        self.assertIn(path, " ".join(self.found(report, "GAP")))

    def test_a_missing_template_of_the_starter_list_is_a_gap(self):
        path = next(path for path in self.templates if path not in self.essential)
        others = [other for other in self.templates if other != path]
        report = self.report("--client-files", self.client_files(others))
        self.assertIn(path, " ".join(self.found(report, "GAP")))

    def test_the_client_table_counts_more_than_the_files(self):
        """A client that has a template but not its checksum cannot create the object."""
        path, others = self.without("SPECIES")
        report = self.report("--client-files", self.client_files(), "--client-table", self.table(others))
        self.assertTrue(any(path in what for what in self.found(report, "BLOCKER")))
        self.assertTrue(any("own template table lacks" in what for what in self.found(report, "GAP")))

    def test_a_file_that_only_the_client_table_knows_is_missing_all_the_same(self):
        """A client that knows the checksum of a template but lacks its file cannot create the object."""
        species, others = self.without("SPECIES")
        table = self.table(self.templates + ["object/tangible/shared_lost.iff", "object/tangible/server_only.iff"])
        report = self.report("--client-files", self.client_files(others), "--client-table", table)
        blockers = [what for what in self.found(report, "BLOCKER") if "that the client files lacks" in what]
        self.assertEqual(len(blockers), 1)
        self.assertIn(species, blockers[0])
        (gap,) = [what for what in self.found(report, "GAP") if "in the client's own table" in what]
        self.assertIn("object/tangible/shared_lost.iff", gap)
        self.assertNotIn("server_only", gap)
        self.assertFalse(any("counts on are there" in what for what in self.found(report, "READY")))

    def test_files_and_a_table_that_agree_are_ready_once(self):
        report = self.report("--client-files", self.client_files(), "--client-table", self.table(self.templates))
        self.assertEqual(len([what for what in self.found(report, "READY") if "counts on are there" in what]), 1)
        self.assertFalse(any("template" in what for what in self.found(report, "GAP")))

    def test_what_only_the_table_of_the_server_has_is_named(self):
        extra = ["object/tangible/shared_new.iff", "object/tangible/new.iff"]
        client, server = self.table(self.templates), self.table(self.templates + extra)
        (gap,) = [what for what in self.found(self.report("--client-table", client, "--server-table", server), "GAP")
                  if "shared templates of the server" in what]
        self.assertIn(extra[0], gap)
        self.assertNotIn(extra[1], gap)
        same = self.report("--client-table", client, "--server-table", client)
        self.assertIn("the template tables of server and client agree", self.found(same, "READY"))

    def test_a_table_that_clients_cannot_search_is_refused(self):
        paths = self.templates[:5]
        broken = {
            "increasing order": self.table(paths, order=lambda entries: sorted(entries, reverse=True)),
            "not its own": self.table(paths, checksum=lambda path: template_crc(path) ^ 1),
            "no FORM CSTB": os.path.join(self.tree({"table.iff": "nothing"}), "table.iff"),
        }
        for reason, path in broken.items():
            status, _, errors = self.run_tool("needs", "--galaxy", "yourgalaxy", "--client-table", path)
            self.assertEqual(status, 2)
            self.assertIn(reason, errors)

    def test_checksums_are_those_of_the_game(self):
        # The game uses CRC-32/BZIP2, whose check value is well known, for its messages as well.
        self.assertEqual(template_crc("123456789"), 0xFC891918)
        self.assertEqual(template_crc("ObjControllerMessage"), 0x80CE5E46)
        table = load_template_table(self.table(self.templates))
        self.assertEqual(sorted(table.values()), self.templates)

    def test_server_and_client_that_disagree_block(self):
        profile = self.galaxy_profile(client=client_galaxy())
        self.assertFalse(any("disagree" in what for what in self.found(self.report(self.save(profile)), "BLOCKER")))
        field = next(f for f in profile["baselines"]["CREO3"]["client"] if f["name"] == "m_condition")
        field.update(wire_type="i32", resolved_type="AutoDeltaVariable<int>")
        found = self.found(self.report(self.save(profile)), "BLOCKER")
        self.assertTrue(any("m_condition" in what for what in found), found)

    def test_drift_from_the_proven_profile_is_a_gap(self):
        profile = self.galaxy_profile()
        changed = copy.deepcopy(profile)
        changed["network_version_id"] = "another"
        report = self.report(self.save(changed), "--proven", self.save(profile))
        self.assertTrue(any("another" in what for what in self.found(report, "GAP")))

    def test_core3_has_no_adapter_yet(self):
        report = self.report("--engine", "core3")
        self.assertIn("this repository does not have", report["next"][0])
        self.assertTrue(any("does not read the sources of Core3" in what for what in self.found(report, "CHECK")))
        status, _, errors = self.run_tool("needs", self.save(self.galaxy_profile()), "--galaxy", "x",
                                          "--engine", "core3")
        self.assertEqual(status, 2)
        self.assertIn("SWG Source lineage", errors)

    def test_core3_goes_on_with_what_comes_after_flight(self):
        ids = [re.match(r"[a-z0-9_.]+", entry["what"]).group() for entry in self.report()["findings"]
               if entry["topic"] == "supports"]
        flight = next(name for name in ids if ".flight." in name)
        stream = next(name for name in ids if ".assets_stream." in name)

        def ahead(engine, *missing):
            has = [argument for name in ids if name not in missing for argument in ("--supports", name)]
            return " ".join(self.report("--engine", engine, *has)["next"])

        self.assertIn("Take on %s next" % stream, ahead("core3", flight, stream))
        self.assertIn("Take on %s next" % flight, ahead("swg-source", flight, stream))
        self.assertNotIn("Take on", ahead("core3", flight))

    def test_only_names_that_a_galaxy_can_publish_are_ready(self):
        longest = "yourgalaxy.server.script.%s.v1" % ("a" * (128 - len("yourgalaxy.server.script..v1")))
        self.assertEqual(len(longest), 128)
        for name in ("yourgalaxy.client.capability.hud.v1", "yourgalaxy.shared.capability.duel.ranked.v12",
                     "yourgalaxy.server.script.duel.v1", "yourgalaxy.shared.assets.hats.v4294967295", longest):
            self.assertIn(name, self.found(self.report("--supports", name), "READY"))
        for name in ("sg.shared.capability.scenes.v1", "sg.server.script.kit.v1", "sg.shared.capability.scene.v2",
                     "yourgalaxy.v1", "yourgalaxy.duel.v1", "yourgalaxy.server.script.v1",
                     "yourgalaxy.server.script..v1", "yourgalaxy.server.script.duel..v1",
                     "yourgalaxy.somewhere.script.duel.v1", "yourgalaxy.server.magic.duel.v1",
                     # What runs in scripts is for the server, and what is on disk for both sides.
                     "yourgalaxy.client.script.duel.v1", "yourgalaxy.server.assets.hats.v1",
                     "yourgalaxy.server.script.Duel.v1", "yourgalaxy.server.script.du-el.v1",
                     "yourgalaxy.server.script.duel.v0", "yourgalaxy.server.script.duel.v01",
                     "yourgalaxy.server.script.duel.v4294967296", "yourgalaxy.server.script.duel.v1\n",
                     "yourgalaxy.server.script.duel.v\u0661", longest.replace(".v1", "a.v1")):
            with self.subTest(name):
                report = self.report("--supports", name)
                self.assertNotIn(name, self.found(report, "READY"))
                self.assertTrue(any(what.startswith(name) for what in self.found(report, "BLOCKER")))

    def test_old_and_foreign_names_are_refused(self):
        for name in ("sys.scene.v1", "othergalaxy.server.script.duel.v1"):
            (what,) = [what for what in self.found(self.report("--supports", name, "--supports", self.SPATIAL),
                                                   "BLOCKER")]
            self.assertIn(name, what)
        own = "yourgalaxy.server.script.sparring.v1"
        self.assertIn(own, self.found(self.report("--supports", own), "READY"))
        old = self.client_files(**{"assets.world.naboo.v1": "sha256:0"})
        self.assertEqual(self.run_tool("needs", "--galaxy", "x", "--client-files", old)[0], 2)
        for galaxy_id in ("sg", "Your Galaxy"):
            self.assertEqual(self.run_tool("needs", "--galaxy", galaxy_id)[0], 2)


def edge(arrangement_index="4", **changes):
    """The Rust files that `check-rust` reads."""
    types = dict({"properties": "DeltaVec<Unicode>", "condition": "i64",
                  "skill_mods": "DeltaMap<String, (i32, i32)>"}, **changes)
    source = "crates/sg-adapter-restoration/src/"
    return {
        source + "wire/mod.rs": WIRE % types,
        source + "dialect.rs": "",
        source + "edge/scene.rs": "const FIRST_ARRANGEMENT: i32 = %s;\nfn f() { g(FIRST_ARRANGEMENT); }\n"
                                  % arrangement_index,
        "crates/sg-adapter-common/src/soe_udp.rs":
            "pub const DEFAULT_CRC_BYTES: u8 = 2;\npub const DEFAULT_MAX_PACKET_SIZE: u32 = 496;\n",
        "crates/sg-adapter-swg-source/src/dialect.rs":
            'pub const NETWORK_VERSION_ID: &str = "20100225-17:43";\npub type SourceCreo3 = Creo3;\n'
            "pub const NUMBER_OF_ATTRIBUTES: usize = 6;\n",
    }


class CheckRust(Temporary):
    def mismatches(self, profile=None, dialect="auto", **changes):
        _, findings, _ = check_rust(profile or self.galaxy_profile(), self.tree(edge(**changes)), dialect)
        # The small galaxy defines two controller messages, and the small edge has as many constants.
        return {(f["where"], f["problem"]): f for f in findings
                if f["severity"] == "MISMATCH" and not f["where"].startswith("controller_messages.")}

    def test_matching_codecs(self):
        self.assertEqual(self.mismatches(), {})

    def test_condition_width(self):
        found = self.mismatches(condition="i32")
        self.assertEqual(set(found), {("BUIO3[1] m_condition", "type"), ("CREO3[1] m_condition", "type"),
                                      ("TANO3[1] m_condition", "type")})

    def test_swg_source_inherits_and_is_checked_for_its_condition(self):
        profile = self.galaxy_profile(hitpoints="int")
        profile["network_version_id"], profile["attributes_count"] = "20100225-17:43", 6
        self.assertEqual({where for where, _ in self.mismatches(profile)},
                         {"BUIO3[1] m_condition", "CREO3[1] m_condition", "TANO3[1] m_condition"})

    def test_subscribed_properties_need_a_delta_vector(self):
        found = self.mismatches(properties="Vec<Unicode>")
        self.assertEqual(set(found), {("SuiEventNotification.m_subscribedProperties", "container")})
        finding = next(iter(found.values()))
        self.assertEqual(finding["rust"], "Vec<Unicode>")
        self.assertTrue(finding["file"].endswith("wire/mod.rs"))
        self.assertEqual(finding["line"], 9)

    def test_an_always_empty_container_stands_for_any_delta_container(self):
        self.assertEqual(self.mismatches(skill_mods="EmptyContainer"), {})
        self.assertIn(("CREO4[1] m_skillMods", "container"), self.mismatches(skill_mods="Vec<u8>"))

    def test_arrangements_start_after_the_anything_slots(self):
        found = self.mismatches(arrangement_index="0")
        self.assertEqual(set(found), {("slots.first_template_arrangement",
                                       "FIRST_ARRANGEMENT, used on lines 2")})
        finding = next(iter(found.values()))
        self.assertEqual((finding["profile"], finding["rust"]), (4, 0))

    def test_field_count_and_order(self):
        profile = self.galaxy_profile()
        fields = profile["baselines"]["PLAY9"]["server"]
        fields.reverse()
        self.assertIn(("PLAY9[0] m_jediState", "order"), self.mismatches(profile))
        fields.append(dict(fields[0], name="m_more"))
        self.assertIn(("PLAY9", "field count of Play9"), self.mismatches(profile))

    def scene_mismatches(self, fields="pub oid: u64, pub container: u64,", **changes):
        files = dict(edge(), **{"crates/sg-adapter-restoration/src/wire/scene.rs": SCENE % fields})
        _, findings, _ = check_rust(self.galaxy_profile(extra=scene(**changes)), self.tree(files))
        return [(f["where"], f["problem"], f["profile"], f["rust"]) for f in findings
                if f["severity"] == "MISMATCH" and not f["where"].startswith("controller_messages.")]

    def test_equal_width_members_that_trade_places(self):
        self.assertEqual(self.scene_mismatches(), [])
        self.assertEqual(self.scene_mismatches(coordinates="yxz"), [
            ("CmdStartScene.startPosition", "order", "startPosition.y", "start_position.x"),
            ("CmdStartScene.startPosition", "order", "startPosition.x", "start_position.y")])
        swapped = [("order", "m_containerId", "oid"), ("order", "m_networkId", "container")]
        self.assertEqual([found[1:] for found in self.scene_mismatches(ids=("m_containerId", "m_networkId"))],
                         swapped)
        found = self.scene_mismatches(fields="pub container: u64, pub oid: u64,")
        self.assertEqual({problem for _, problem, _, _ in found}, {"order"})
        self.assertEqual(len(found), 2)

    def test_an_unexplained_name_is_a_mismatch(self):
        found = self.scene_mismatches(fields="pub oid: u64, pub parent: u64,")
        self.assertEqual(found, [("UpdateContainmentMessage.m_containerId", "name", "m_containerId", "parent")])
        profile = self.galaxy_profile()
        profile["baselines"]["CREO1"]["server"][0]["name"] = "m_credits"
        self.assertEqual(set(self.mismatches(profile)), {("CREO1[0] m_credits", "name")})

    def test_client_only_drift_is_a_mismatch(self):
        self.assertEqual(self.mismatches(self.galaxy_profile(client=client_galaxy())), {})
        core_dir = self.tree(edge())
        for drifted in self.drifted_clients():
            found = {where for where, _ in self.mismatches(drifted)}
            for package in ("TANO3", "CREO3", "BUIO3"):
                self.assertIn("client %s[1] m_condition" % package, found)
                self.assertIn("client_parity.%s[1].m_condition" % package, found)
            status, out, _ = self.run_tool("check-rust", self.save(drifted), "--core", core_dir,
                                           "--fail-on-mismatch")
            self.assertEqual(status, 1)
            self.assertIn("MISMATCH client TANO3[1] m_condition: type", out)

    def test_a_codec_both_sides_reject_is_reported_once(self):
        found = self.mismatches(self.galaxy_profile(client=client_galaxy()), condition="i32")
        self.assertEqual({where for where, _ in found},
                         {"BUIO3[1] m_condition", "CREO3[1] m_condition", "TANO3[1] m_condition"})

    def test_the_ghost_and_the_wearables_must_be_where_the_adapter_puts_them(self):
        core_dir = self.tree(edge())
        for name, slot in (("arrangement_player_object", "ghost"), ("wearables/shirt", "chest1"),
                           ("wearables/shoe", "shoes")):
            for options, shown in (([{"index": 5, "slots": [slot]}], "5"),
                                   ([{"index": 4, "slots": ["ring_l"]}, {"index": 5, "slots": [slot]}], "5"),
                                   ([{"index": 4, "slots": ["ring_l"]}], "absent"), (None, "absent")):
                profile = self.galaxy_profile()
                self.assertEqual(profile["slots"]["anything_slot_count"], 4)
                if options:
                    profile["slots"]["arrangements"][name] = options
                else:
                    del profile["slots"]["arrangements"][name]
                found = self.mismatches(profile)
                self.assertEqual(set(found), {
                    ("arrangements." + name, "FIRST_ARRANGEMENT does not lead to " + slot)})
                finding = next(iter(found.values()))
                self.assertEqual((finding["profile"], finding["rust"], finding["line"]), (shown, 4, 1))
                status, out, _ = self.run_tool("check-rust", self.save(profile), "--core", core_dir,
                                               "--fail-on-mismatch")
                self.assertEqual(status, 1)
                self.assertIn("MISMATCH arrangements.%s" % name, out)

    def test_an_adapter_without_an_arrangement_constant_is_a_mismatch(self):
        files = edge()
        path = "crates/sg-adapter-restoration/src/edge/scene.rs"
        files[path] = files[path].replace("FIRST_ARRANGEMENT", "SLOT")
        found = {f["where"] for f in check_rust(self.galaxy_profile(), self.tree(files))[1]
                 if f["severity"] == "MISMATCH"}
        self.assertIn("slots.first_template_arrangement", found)

    def test_an_array_does_not_match_one_value(self):
        raw = raw_type("int64 value[2];")
        profile = self.galaxy_profile(hitpoints="Raw", extra=raw)
        self.assertEqual(self.mismatches(profile, condition="[i64; 2]"), {})
        self.assertEqual(set(self.mismatches(profile)), {
            ("%s[1] m_condition" % package, "layout") for package in ("TANO3", "CREO3", "BUIO3")})
        single = self.galaxy_profile(hitpoints="Raw", extra=raw_type("int64 value;"))
        self.assertEqual(impacts(diff(single, profile))["TANO3.m_condition"], RECOMPILE)

    def test_what_a_profile_lacks_is_information(self):
        profile = self.galaxy_profile()
        profile["slots"] = profile["creature_movement"] = None
        _, findings, _ = check_rust(profile, self.tree(edge()))
        severities = {f["where"]: f["severity"] for f in findings}
        self.assertEqual([severities[where] for where in ("slots", "creature_movement", "client")], ["INFO"] * 3)

    def test_an_unknown_rust_type_is_a_mismatch(self):
        found = self.mismatches(condition="Mystery")
        self.assertEqual({problem for _, problem in found}, {"cannot read condition: unknown Rust type Mystery"})

    def test_an_unknown_network_version_needs_a_dialect(self):
        profile = self.galaxy_profile()
        profile["network_version_id"] = "9"
        with self.assertRaises(ProfileError):
            self.mismatches(profile)
        self.assertEqual({where for where, _ in self.mismatches(profile, dialect="restoration")},
                         {"network_version_id"})

    def test_exit_status(self):
        profile = self.save(self.galaxy_profile())
        core_dir = self.tree(edge(properties="Vec<Unicode>"))
        self.assertEqual(self.run_tool("check-rust", profile, "--core", core_dir)[0], 0)
        status, out, _ = self.run_tool("check-rust", profile, "--core", core_dir, "--fail-on-mismatch")
        self.assertEqual(status, 1)
        self.assertIn("MISMATCH SuiEventNotification.m_subscribedProperties", out)


class Constructors(Temporary):
    """Messages whose sending constructor disagrees with the one that receives them."""

    SWAPPED = ("m_subscribedEventIndex", "m_pageId", "m_subscribedProperties")

    def profile(self, server=None, client=None):
        profile = extract(self.tree(dict(galaxy(), **notification(**server or {}))),
                          self.tree(dict(client_galaxy(), **notification(**client or {}))))
        profile["unresolved"] = []
        return profile

    def core_dir(self):
        files = edge()
        path = "crates/sg-adapter-restoration/src/wire/mod.rs"
        files[path] = files[path].replace("pub page_id: i32,", "pub page_id: i32, pub event_index: i32,")
        return self.tree(files)

    def check(self, profile):
        """The exit status of `check-rust` and its mismatches, apart from those of the small tree."""
        _, out, _ = self.run_tool("check-rust", self.save(profile), "--core", self.core_dir(), "--fail-on-mismatch")
        return [line for line in out.split("\n")
                if line.startswith("MISMATCH") and not line.startswith("MISMATCH controller_messages.")]

    def test_constructors_that_agree(self):
        profile = self.profile()
        self.assertEqual(profile["server_client_parity"]["mismatches"], [])
        self.assertNotIn("constructor_variants", profile["messages"]["SuiEventNotification"])
        self.assertEqual(self.check(profile), [])
        self.assertEqual(diff(profile, copy.deepcopy(profile)), [])

    def test_a_constructor_of_one_side_that_sends_something_else_fails_every_check(self):
        proven = self.profile()
        for sends in (self.SWAPPED, self.SWAPPED[1:], self.SWAPPED[1::-1] + ("m_other", "m_subscribedProperties"),
                      ("m_pageId", "m_other", "m_subscribedProperties"), ()):
            for side in ("server", "client"):
                drifted = self.profile(**{side: {"sends": sends}})
                where = "%s messages.SuiEventNotification" % side
                self.assertEqual(drifted["server_client_parity"]["status"], "mismatch")
                self.assertEqual([(entry["where"], entry["problem"])
                                  for entry in drifted["server_client_parity"]["mismatches"]],
                                 [(where, "constructors disagree")])
                for before, after in ((proven, drifted), (drifted, proven), (drifted, drifted)):
                    self.assertEqual(impacts(diff(before, after))[where], SHIM_CHANGE)
                    status, _, _ = self.run_tool("diff", self.save(before), self.save(after), "--fail-on-drift")
                    self.assertEqual(status, 1)
                found = self.check(drifted)
                self.assertEqual(len(found), 1)
                self.assertTrue(found[0].startswith("MISMATCH %s: constructors disagree, receives" % where), found)

    def test_a_profile_without_a_client_is_checked_too(self):
        profile = self.profile(server={"sends": self.SWAPPED})
        profile["client"] = profile["server_client_parity"] = None
        for sides in profile["baselines"].values():
            del sides["client"]
        self.assertEqual(len(self.check(profile)), 1)
        self.assertTrue(is_breaking(diff(profile, copy.deepcopy(profile))))

    def test_extract_reports_the_disagreement(self):
        status, _, errors = self.run_tool(
            "extract", "--server", self.tree(dict(galaxy(), **notification(sends=self.SWAPPED))), "--out", "-")
        self.assertEqual(status, 2)  # The small tree lacks most messages.
        self.assertIn("server messages.SuiEventNotification: constructors disagree, receives (m_pageId: i32, ", errors)

    def login(self, *constructors):
        path = GAME_MESSAGES + "clientLoginServer/LoginClientId"
        lists = constructors + (("Archive::ReadIterator & source", ("id", "key", "version", "guid")),)
        return self.galaxy_profile(extra={
            path + ".h": "class LoginClientId : public GameNetworkMessage { Archive::AutoVariable<std::string> id;"
                         "Archive::AutoVariable<std::string> key; Archive::AutoVariable<std::string> version;"
                         "Archive::AutoVariable<std::string> guid; };\n",
            path + ".cpp": "".join("LoginClientId::LoginClientId(%s) { %s }\n" % (
                parameters, " ".join("addVariable(%s);" % member for member in members))
                for parameters, members in lists)})

    def test_only_the_known_short_form_is_accepted(self):
        full, short = ("int a", ("id", "key", "version", "guid")), ("int a, int b", ("id", "key", "version"))
        proven = self.login(full, short)
        mismatches, notes = constructors(proven)
        self.assertEqual((mismatches, notes),
                         ([], ["server messages.LoginClientId: may be sent as id, key, version"]))
        self.assertFalse(is_breaking(diff(proven, copy.deepcopy(proven))))
        for others in ((full, ("int b", ("key", "id", "version"))), (full, ("int b", ("id", "key"))), (short, short)):
            drifted = self.login(*others)
            self.assertEqual(len(constructors(drifted)[0]), 1, others)
            self.assertTrue(is_breaking(diff(proven, drifted)))
        # Neither is wrong by itself, but adapter code has to know which forms exist.
        self.assertEqual(impacts(diff(proven, self.login(full))), {"LoginClientId": SHIM_CHANGE})

    def test_login_client_id_exemption_requires_exact_four_member_receiver(self):
        path = GAME_MESSAGES + "clientLoginServer/LoginClientId"
        for extra_members, full_names in (
            ("Archive::AutoVariable<std::string> guid; Archive::AutoVariable<std::string> region;",
             ("id", "key", "version", "guid", "region")),
            ("Archive::AutoVariable<std::string> requiredData;",
             ("id", "key", "version", "requiredData")),
        ):
            profile = self.galaxy_profile(extra={
                path + ".h": "class LoginClientId : public GameNetworkMessage { "
                             "Archive::AutoVariable<std::string> id; Archive::AutoVariable<std::string> key; "
                             "Archive::AutoVariable<std::string> version; %s };\n" % extra_members,
                path + ".cpp":
                    "LoginClientId::LoginClientId(int a) { %s }\n"
                    "LoginClientId::LoginClientId(Archive::ReadIterator & source) { %s }\n" % (
                        " ".join("addVariable(%s);" % m for m in ("id", "key", "version")),
                        " ".join("addVariable(%s);" % m for m in full_names),
                    ),
            })
            mismatches, _ = constructors(profile)
            self.assertEqual(len(mismatches), 1, full_names)
            self.assertTrue(is_breaking(diff(profile, copy.deepcopy(profile))))

    def test_noexcept_and_conditional_constructors_are_not_silently_skipped(self):
        # A swapped `noexcept(sizeof(int) == 4)` sending constructor must be parsed and flagged.
        files = dict(galaxy(), **notification(sends=self.SWAPPED))
        cpp_path = GAME_MESSAGES + "clientGameServer/SuiEventNotification.cpp"
        files[cpp_path] = files[cpp_path].replace(
            "SuiEventNotification::SuiEventNotification(int page, int event)",
            "SuiEventNotification::SuiEventNotification(int page, int event) noexcept(sizeof(int) == 4)",
        )
        self.assertIn("noexcept(sizeof(int) == 4)", files[cpp_path])
        profile = extract(self.tree(files), self.tree(dict(client_galaxy(), **notification())))
        mismatches, _ = constructors(profile)
        self.assertEqual([(m["where"], m["problem"]) for m in mismatches],
                         [("server messages.SuiEventNotification", "constructors disagree")])

        # Runtime conditional registrations (if, do..while, ternary, void{} ternary, short-circuit &&/||, early return) must fail extraction.
        for replacement in (
            "if (page > 0) addVariable(m_subscribedProperties);",
            "do { addVariable(m_subscribedProperties); } while (page > 0);",
            "(page > 0 ? addVariable(m_subscribedProperties) : (void)0);",
            "page > 0 ? void{} : addVariable(m_subscribedProperties);",
            "page > 0 && (addVariable(m_subscribedProperties), true);",
            "if (page < 0) return; addVariable(m_subscribedProperties);",
        ):
            cond_files = dict(galaxy(), **notification())
            cond_files[cpp_path] = cond_files[cpp_path].replace(
                "addVariable(m_subscribedProperties);",
                replacement,
                1,
            )
            cond_profile = extract(self.tree(cond_files), self.tree(dict(client_galaxy(), **notification())))
            unresolved = {e["where"]: e["error"] for e in cond_profile["unresolved"]}
            self.assertIn("server messages.SuiEventNotification", unresolved, replacement)
            self.assertIn("conditional", unresolved["server messages.SuiEventNotification"], replacement)


class RustPuts(Temporary):
    def test_hand_written_codecs(self):
        source = RustSource()
        source.read(self.tree({"x.rs": """
            pub type Vec3 = [f32; 3];
            pub struct Bits { pub bits: u32, pub bytes: Vec<u8> }
            impl Archive for Bits {
                fn put(&self, writer: &mut ArchiveWriter) {
                    writer.count(self.bytes.len());
                    self.bits.put(writer);
                    writer.raw(&self.bytes);
                    false.put(writer);
                }
            }
            pub struct Odd { pub x: u8 }
            impl Archive for Odd { fn put(&self, writer: &mut ArchiveWriter) { self.x.swap_bytes().put(writer); } }
        """}), "x.rs")
        self.assertEqual(source.atoms("(Vec3, Bits)"),
                         ["f32", "f32", "f32", "u32", "u32", ("array", ("u8",)), "bool"])
        with self.assertRaises(Unresolved):
            source.atoms("Odd")


@unittest.skipUnless(HAS_SERVER, "no server repository")
class RealTrees(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.profile = extract(SERVER, CLIENT if HAS_CLIENT else None)

    def field(self, package, name):
        return next(f for f in self.profile["baselines"][package]["server"] if f["name"] == name)

    def test_everything_is_resolved(self):
        self.assertEqual(self.profile["unresolved"], [])
        self.assertEqual(len(self.profile["messages"]), len(MESSAGES))
        self.assertEqual(len(self.profile["baselines"]), 14)

    def test_extraction_is_deterministic_and_names_no_local_path(self):
        again = extract(SERVER, CLIENT if HAS_CLIENT else None)
        text = json.dumps(self.profile, sort_keys=True)
        self.assertEqual(text, json.dumps(again, sort_keys=True))
        self.assertNotIn(os.path.dirname(os.path.abspath(SERVER)), text)

    def test_restoration_layouts(self):
        self.assertEqual(self.profile["network_version_id"], "4.1.0.0")
        self.assertEqual(self.profile["attributes_count"], 13)
        for package in ("TANO3", "CREO3", "BUIO3"):
            self.assertEqual(self.field(package, "m_condition")["resolved_type"], "AutoDeltaVariable<long long>")
        self.assertEqual(self.field("CREO6", "m_movementPercent")["wire_type"], "f32")
        self.assertEqual(self.field("PLAY9", "m_jediState")["declared_by"], "SwgPlayerObject")
        properties = self.profile["messages"]["SuiEventNotification"]["fields"][2]
        self.assertEqual((properties["name"], properties["wire_type"]),
                         ("m_subscribedProperties", "AutoDeltaVector<unicode>"))

    @unittest.skipUnless(HAS_CLIENT, "no client repository")
    def test_server_and_client_agree(self):
        self.assertEqual(self.profile["server_client_parity"]["mismatches"], [])

    def test_ghost_and_wearable_arrangements(self):
        if self.profile["slots"] is None:
            self.skipTest("no game data")
        arrangements = self.profile["slots"]["arrangements"]
        self.assertEqual(self.profile["slots"]["anything_slot_count"], 4)
        self.assertEqual(arrangements["arrangement_player_object"], [{"index": 4, "slots": ["ghost"]}])
        for name in ("shirt", "pants", "shoe", "jacket_longsleeve"):
            self.assertEqual([option["index"] for option in arrangements["wearables/" + name]], [4])

    def test_every_codec_of_this_repository_can_be_read(self):
        dialect, findings, checked = check_rust(self.profile, CORE_ROOT)
        self.assertEqual(dialect, "restoration")
        self.assertEqual(checked["packages"], 14)
        self.assertGreater(checked["messages"], 0)
        self.assertEqual([f for f in findings if f["problem"].startswith("cannot read")], [])

    def mismatches(self, profile):
        return {f["where"] for f in check_rust(profile, CORE_ROOT)[1] if f["severity"] == "MISMATCH"}

    def test_the_codecs_of_this_repository_match(self):
        self.assertEqual(self.mismatches(self.profile), set())

    def test_a_displaced_ghost_is_a_mismatch(self):
        other = copy.deepcopy(self.profile)
        other["slots"]["arrangements"]["arrangement_player_object"][0]["index"] = 5
        self.assertEqual(other["slots"]["anything_slot_count"], 4)
        self.assertEqual(self.mismatches(other), {"arrangements.arrangement_player_object"})

    @unittest.skipUnless(HAS_CLIENT, "no client repository")
    def test_a_swap_in_the_sending_constructor_of_the_real_client_is_found(self):
        text, edited = SourceTree.text, []

        def swapped(tree, path):
            found = text(tree, path)
            if not (tree.root.startswith(CLIENT) and path.endswith("/SuiEventNotification.cpp")):
                return found
            page, event = "addVariable(m_pageId);", "addVariable(m_subscribedEventIndex);"
            head, sending, rest = found.partition("SuiEventNotification::SuiEventNotification(int pageId")
            constructor, receiving, tail = rest.partition("SuiEventNotification::SuiEventNotification(Archive")
            self.assertTrue(page in constructor and event in constructor and receiving)
            edited.append(path)
            constructor = constructor.replace(page, "@").replace(event, page).replace("@", event)
            return head + sending + constructor + receiving + tail

        with mock.patch.object(SourceTree, "text", swapped):
            other = extract(SERVER, CLIENT)
        self.assertTrue(edited)
        where = "client messages.SuiEventNotification"
        self.assertEqual([entry["where"] for entry in other["server_client_parity"]["mismatches"]], [where])
        self.assertEqual(self.mismatches(other), {where})
        with tempfile.TemporaryDirectory() as directory:
            paths = [os.path.join(directory, name) for name in ("proven.json", "drifted.json")]
            for path, profile in zip(paths, (self.profile, other)):
                with open(path, "w", encoding="utf-8") as out:
                    json.dump(profile, out)
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(sg_profile.main(["diff"] + paths + ["--fail-on-drift"]), 1)
                self.assertEqual(sg_profile.main(
                    ["check-rust", paths[1], "--core", CORE_ROOT, "--fail-on-mismatch"]), 1)

    def test_layout_drift_of_the_real_trees_is_found(self):
        def swap(fields, first, second):
            at, to = ([f["name"] for f in fields].index(name) for name in (first, second))
            fields[at], fields[to] = fields[to], fields[at]

        other = copy.deepcopy(self.profile)
        swap(other["structs"]["Vector"]["fields"], "x", "y")
        self.assertIn("SCLT6[3] m_labelLocationOffset", self.mismatches(other))
        self.assertEqual(impacts(diff(self.profile, other))["SCLT6.m_labelLocationOffset"], RECOMPILE)
        other = copy.deepcopy(self.profile)
        swap(other["messages"]["UpdateContainmentMessage"]["fields"], "m_networkId", "m_containerId")
        self.assertIn("UpdateContainmentMessage.m_networkId", self.mismatches(other))
        self.assertEqual(impacts(diff(self.profile, other))["UpdateContainmentMessage"], SHIM_CHANGE)
        if HAS_CLIENT:
            for package in ("TANO3", "CREO3"):
                other = copy.deepcopy(self.profile)
                field = next(f for f in other["baselines"][package]["client"] if f["name"] == "m_condition")
                field.update(wire_type="i32", resolved_type="AutoDeltaVariable<int>")
                self.assertIn("client %s[8] m_condition" % package, self.mismatches(other))
                self.assertEqual(impacts(diff(self.profile, other))["client %s.m_condition" % package], RECOMPILE)


if __name__ == "__main__":
    unittest.main()
