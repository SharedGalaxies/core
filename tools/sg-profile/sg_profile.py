#!/usr/bin/env python3
"""Extracts, compares and checks Galaxy Profiles, and says what a galaxy still needs to join.

See docs/wire-protocol-audit.md and docs/joining-as-a-galaxy.md.
"""

import argparse
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

from sgprofile import SCHEMA_VERSION, ProfileError  # noqa: E402
from sgprofile.diff import IMPACTS, NO_IMPACT, diff, is_breaking  # noqa: E402
from sgprofile.extract import extract  # noqa: E402
from sgprofile.needs import (BLOCKER, ENGINES, LEVELS, RESERVED_GALAXIES, SWG_SOURCE,  # noqa: E402
                             load_client_files, load_template_table, needs, next_steps)
from sgprofile.parity import describe, disagreements  # noqa: E402
from sgprofile.rustcheck import MISMATCHED, check_rust  # noqa: E402

OK, FOUND, FAILED = 0, 1, 2
HOME = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def main(arguments=None):
    parser = argparse.ArgumentParser(prog="sg-profile", description=__doc__)
    commands = parser.add_subparsers(dest="command", metavar="COMMAND")
    commands.required = True

    command = commands.add_parser("extract", help="write the Galaxy Profile of an Origin Galaxy")
    command.add_argument("--server", required=True, help="server repository")
    command.add_argument("--client", help="client repository, to cross-check the server with")
    command.add_argument("--dsrc", help="shared game data, up to and including `game` "
                                        "(default: the server repository's dsrc, if present)")
    command.add_argument("--out", required=True, help="profile to write, or - for standard output")
    command.set_defaults(run=_extract)

    command = commands.add_parser("diff", help="classify the differences between two profiles")
    command.add_argument("before")
    command.add_argument("after")
    command.add_argument("--fail-on-drift", action="store_true",
                         help="exit with 1 if any difference needs work")
    command.add_argument("--verbose", action="store_true", help="list differences without impact, too")
    command.add_argument("--json", action="store_true", help="print JSON")
    command.set_defaults(run=_diff)

    command = commands.add_parser("check-rust", help="compare the Edge codecs with a profile")
    command.add_argument("profile")
    command.add_argument("--core", required=True, help="root of this repository")
    command.add_argument("--dialect", choices=("auto", "restoration", "swg-source"), default="auto",
                         help="codecs to check (default: those for the profile's network version)")
    command.add_argument("--fail-on-mismatch", action="store_true", help="exit with 1 on a mismatch")
    command.add_argument("--json", action="store_true", help="print JSON")
    command.set_defaults(run=_check_rust)

    command = commands.add_parser("needs", help="say what a galaxy's server still needs for Shared Spaces")
    command.add_argument("profile", nargs="?", help="profile of the galaxy (none for Core3)")
    command.add_argument("--galaxy", required=True, help="id of the galaxy, such as `restoration`")
    command.add_argument("--engine", choices=ENGINES, default=SWG_SOURCE,
                         help="what the server descends from (default: %(default)s)")
    command.add_argument("--supports", action="append", default=[], metavar="ID",
                         help="a capability or module that works already, once for each")
    command.add_argument("--client-files", help="list from `shared-core scene client-files`")
    command.add_argument("--client-table", help="the client's misc/object_template_crc_string_table.iff")
    command.add_argument("--server-table", help="the server's, to compare with it")
    command.add_argument("--proven", help="profile that the adapter was proven with, to find drift")
    command.add_argument("--core", default=HOME, help="this repository (default: where the tool is)")
    command.add_argument("--fail-on-blocker", action="store_true", help="exit with 1 if there is a blocker")
    command.add_argument("--json", action="store_true", help="print JSON")
    command.set_defaults(run=_needs)

    options = parser.parse_args(arguments)
    try:
        return options.run(options)
    except (ProfileError, OSError) as error:
        print("sg-profile: %s" % error, file=sys.stderr)
        return FAILED


def _extract(options):
    profile = extract(options.server, options.client, options.dsrc)
    text = json.dumps(profile, indent=2, sort_keys=True) + "\n"
    if options.out == "-":
        sys.stdout.write(text)
    else:
        with open(options.out, "w", encoding="utf-8") as out:
            out.write(text)
    report = sys.stderr
    print("network version %s, %s attributes, %d baseline packages, %d messages" % (
        profile["network_version_id"], profile["attributes_count"],
        len(profile["baselines"]), len(profile["messages"])), file=report)
    parity = profile["server_client_parity"]
    if parity:
        print("server and client: %s" % parity["status"], file=report)
    for entry in disagreements(profile):
        print("  %s: %s, %s" % (entry["where"], entry["problem"], describe(entry)), file=report)
    for warning in profile["warnings"]:
        print("warning: %s" % warning, file=report)
    for problem in profile["unresolved"]:
        print("unresolved: %(where)s: %(error)s" % problem, file=report)
    return FAILED if profile["unresolved"] else OK


def load(path):
    """Reads a complete profile. Comparing with an incomplete one would hide differences."""
    with open(path, encoding="utf-8") as source:
        try:
            profile = json.load(source)
        except ValueError as error:
            raise ProfileError("%s is not a profile: %s" % (path, error))
    version = profile.get("schema_version") if isinstance(profile, dict) else None
    if version != SCHEMA_VERSION:
        raise ProfileError("%s has schema version %s, expected %d" % (path, version, SCHEMA_VERSION))
    if profile["unresolved"]:
        raise ProfileError("%s is incomplete: %d unresolved entries" % (path, len(profile["unresolved"])))
    return profile


def _diff(options):
    before, after = load(options.before), load(options.after)
    differences = diff(before, after)
    if not (before["client"] and after["client"]):
        print("client layouts not compared: %s without client sources" % " and ".join(
            path for path, profile in ((options.before, before), (options.after, after))
            if not profile["client"]), file=sys.stderr)
    if options.json:
        print(json.dumps(differences, indent=2, sort_keys=True))
    else:
        for impact in IMPACTS:
            found = [entry for entry in differences if entry["impact"] == impact]
            print("%s: %d" % (impact, len(found)))
            for entry in found if impact != NO_IMPACT or options.verbose else ():
                print("  %(where)s: %(change)s, %(before)s -> %(after)s" % entry)
    return FOUND if options.fail_on_drift and is_breaking(differences) else OK


def _needs(options):
    if options.engine != SWG_SOURCE and (options.profile or options.proven):
        raise ProfileError("profiles are of servers of the SWG Source lineage only")
    if not re.match(r"^[a-z0-9_-]+$", options.galaxy) or options.galaxy in RESERVED_GALAXIES:
        raise ProfileError("a galaxy's id has lowercase letters, digits, `-` and `_` only, and is none of %s"
                           % ", ".join(RESERVED_GALAXIES))
    if options.server_table and not options.client_table:
        raise ProfileError("--server-table is compared with --client-table, which is missing")
    if options.proven and not options.profile:
        raise ProfileError("--proven is compared with a profile, which is missing")

    def read(reader, path):
        return reader(path) if path else None

    findings = needs(
        read(load, options.profile), options.galaxy, options.engine, options.supports,
        client_files=read(load_client_files, options.client_files),
        client_table=read(load_template_table, options.client_table),
        server_table=read(load_template_table, options.server_table),
        proven=read(load, options.proven), core_dir=options.core)
    steps = next_steps(findings, options.galaxy, options.engine, options.supports)
    counts = {level: sum(entry["level"] == level for entry in findings) for level in LEVELS}
    if options.json:
        print(json.dumps({"galaxy": options.galaxy, "findings": findings, "next": steps},
                         indent=2, sort_keys=True))
    else:
        print("What %s needs for Shared Spaces" % options.galaxy)
        for level in LEVELS:
            if counts[level]:
                print("\n%s" % level)
            for entry in findings:
                if entry["level"] == level:
                    print("  %(topic)s: %(what)s" % entry)
                    if entry["todo"]:
                        print("      -> %(todo)s" % entry)
        print("\nNext")
        for number, step in enumerate(steps, 1):
            print("  %d. %s" % (number, step))
        print("\n" + ", ".join("%s=%d" % (level.lower(), counts[level]) for level in LEVELS))
    return FOUND if options.fail_on_blocker and counts[BLOCKER] else OK


def _check_rust(options):
    profile = load(options.profile)
    dialect, findings, checked = check_rust(profile, options.core, options.dialect)
    counts = {}
    for finding in findings:
        counts[finding["severity"]] = counts.get(finding["severity"], 0) + 1
    if options.json:
        print(json.dumps({"dialect": dialect, "checked": checked, "findings": findings},
                         indent=2, sort_keys=True))
    else:
        for finding in findings:
            print(_describe(finding))
        print("%s dialect: %d packages, %d fields, %d messages and %d constants checked against the %s" % (
            dialect, checked["packages"], checked["fields"], checked["messages"], checked["constants"],
            "server and client" if profile["client"] else "server only"))
        print("%d mismatches, %d warnings, %d notes" % tuple(
            counts.get(severity, 0) for severity in (MISMATCHED, "WARNING", "INFO")))
    return FOUND if options.fail_on_mismatch and counts.get(MISMATCHED) else OK


def _describe(finding):
    text = "%(severity)s %(where)s: %(problem)s" % finding
    if finding["profile"] is not None and finding["rust"] is None:
        text += ": %s" % finding["profile"]
    elif finding["rust"] is not None:
        text += ", profile %s, Rust %s" % (finding["profile"], finding["rust"])
    if finding.get("file"):
        text += "\n    %s:%d" % (finding["file"], finding["line"])
    return text


if __name__ == "__main__":
    sys.exit(main())
