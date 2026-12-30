"""Type expressions, and the wire types they are reduced to.

A wire type is written as text, so that profiles stay readable: a scalar (`i32`, `f32`, `bool`), a
string (`string`, `unicode`), `bytes`, a struct name, or a container such as
`AutoDeltaVector<unicode>`. `tuple<i64, i64>` is an array of two elements. `NetworkId` and
`CachedNetworkId` are both `oid`, eight bytes.
"""

import re
from collections import namedtuple

SCALARS = {
    "bool": 1, "i8": 1, "u8": 1, "i16": 2, "u16": 2, "i32": 4, "u32": 4,
    "i64": 8, "u64": 8, "oid": 8, "f32": 4, "f64": 8,
}
# `vector` also stands for `std::set` and `std::deque`: a count, then the items.
COUNTED = ("AutoArray", "vector")
# A count, a change counter, then the items.
DELTA_LISTS = ("AutoDeltaVector", "AutoDeltaSet")

_TOKEN = re.compile(r"\s*(::|[A-Za-z_]\w*|\d+|[<>,*&()\[\];])")
_SCALAR_WORDS = {"unsigned", "signed", "long", "short", "int", "char", "__int64", "double"}
_DROPPED_WORDS = {"const", "volatile", "mutable", "typename", "enum", "struct", "class"}


class Type:
    """A parsed type: a name without qualifiers, its template arguments, and pointer depth."""

    __slots__ = ("name", "args", "pointers")

    def __init__(self, name, args=(), pointers=0):
        self.name = name
        self.args = tuple(args)
        self.pointers = pointers

    def __str__(self):
        args = "<%s>" % ", ".join(map(str, self.args)) if self.args else ""
        return self.name + args + "*" * self.pointers

    def __eq__(self, other):
        return str(self) == str(other)

    def __hash__(self):
        return hash(str(self))


def tokenize(text):
    tokens, position = [], 0
    text = text.strip()
    while position < len(text):
        match = _TOKEN.match(text, position)
        if not match:
            raise ValueError("cannot parse type %r" % text)
        tokens.append(match.group(1))
        position = match.end()
    return tokens


def parse_type(text):
    """Parses a C++ type, or a wire type, which has the same syntax."""
    tokens = tokenize(text)
    parsed, rest = _parse(tokens, 0)
    if rest != len(tokens):
        raise ValueError("cannot parse type %r" % text)
    return parsed


def _parse(tokens, at):
    words, name, args, pointers = [], "", [], 0
    while at < len(tokens):
        token = tokens[at]
        if token in _DROPPED_WORDS:
            at += 1
        elif token in _SCALAR_WORDS and not name:
            words.append(token)
            at += 1
        elif token == "::":
            name += "::" if name else ""
            at += 1
        elif token == "<" and name:
            at += 1
            while tokens[at:at + 1] != [">"]:
                argument, at = _parse(tokens, at)
                args.append(argument)
                if tokens[at:at + 1] == [","]:
                    at += 1
                elif tokens[at:at + 1] != [">"]:
                    raise ValueError("unbalanced template arguments")
            at += 1
        elif token in "*&":
            pointers += token == "*"
            at += 1
        elif re.match(r"\w", token) and not words and (not name or name.endswith("::")):
            name += token
            at += 1
        else:
            break
    if words:
        name = _builtin(words)
    if not name:
        raise ValueError("empty type")
    return Type(name, args, pointers), at


def _builtin(words):
    unsigned = "unsigned " if "unsigned" in words else ""
    if "double" in words:
        return "double"
    if "char" in words:
        return unsigned + ("signed char" if "signed" in words else "char")
    if "short" in words:
        return unsigned + "short"
    if "__int64" in words or words.count("long") > 1:
        return unsigned + "long long"
    return unsigned + ("long" if "long" in words else "int")


# The widths `Archive::put` writes, whatever the platform: `long` is always four bytes.
BUILTINS = {
    "bool": "bool", "char": "i8", "signed char": "i8", "unsigned char": "u8",
    "short": "i16", "unsigned short": "u16", "int": "i32", "unsigned int": "u32",
    "long": "i32", "unsigned long": "u32", "long long": "i64", "unsigned long long": "u64",
    "float": "f32", "double": "f64", "size_t": "u32",
    "int8_t": "i8", "uint8_t": "u8", "int16_t": "i16", "uint16_t": "u16",
    "int32_t": "i32", "uint32_t": "u32", "int64_t": "i64", "uint64_t": "u64",
    # The Windows SDK's `unsigned char`.
    "boolean": "u8",
    "std::string": "string", "string": "string", "Unicode::String": "unicode",
    "ByteStream": "bytes", "Archive::ByteStream": "bytes",
}


# One value on the wire. `path` leads to it from the outermost type, as `(struct, member)` pairs; the
# struct is `None` for positions in a pair. `atom` is a scalar or string name, or a tuple of a kind
# and the leaves of one element.
Leaf = namedtuple("Leaf", "path atom")


def trace(wire, structs):
    """Reduces a wire type to its leaves, the sequence of values it writes.

    Structs, pairs and vectors leave no trace on the wire, so they are replaced by their members. The
    path of a leaf still tells which member it is.
    """
    return _trace(parse_type(wire), structs, ())


def flatten(wire, structs):
    """The atoms of a wire type: its leaves without their paths."""
    return strip(trace(wire, structs))


def strip(leaves):
    return [leaf.atom if isinstance(leaf.atom, str) else (leaf.atom[0], tuple(strip(leaf.atom[1])))
            for leaf in leaves]


def under(owner, member, leaves):
    """The leaves of a member, as leaves of its owner."""
    return [Leaf(((owner, member),) + leaf.path, leaf.atom) for leaf in leaves]


def _trace(wire, structs, inside):
    name, args = wire.name, wire.args
    if name == "bytes":
        return [Leaf((), ("counted", (Leaf((), "u8"),)))]
    if args:
        element = [_trace(argument, structs, inside) for argument in args]
        if len(element) > 1 or name == "tuple":
            element = [under(None, str(index), leaves) for index, leaves in enumerate(element)]
        element = [leaf for leaves in element for leaf in leaves]
        if name in ("pair", "tuple"):
            return element
        kind = ("counted" if name in COUNTED else "delta" if name in DELTA_LISTS
                else "delta_map" if name == "AutoDeltaMap" else name)
        return [Leaf((), (kind, tuple(element)))]
    layout = structs.get(name)
    if layout and layout.get("fields") is not None and name not in inside:
        return [leaf for field in layout["fields"] for leaf in under(
            name, field["name"], _trace(parse_type(field["wire_type"]), structs, inside + (name,)))]
    return [Leaf((), name)]


def show(atom):
    if isinstance(atom, str):
        return atom
    names = {"counted": "vector", "delta": "AutoDeltaVector", "delta_map": "AutoDeltaMap"}
    return "%s<%s>" % (names.get(atom[0], atom[0]), ", ".join(map(show, atom[1])))


SAME, NOTE, MISMATCH = 0, 1, 2


def compare_atoms(left, right):
    """Compares two atoms. `NOTE` means equal bytes that the two sides interpret differently."""
    if left == right:
        return SAME
    if isinstance(left, str) and isinstance(right, str):
        integers = left in SCALARS and right in SCALARS and "f" not in left + right
        if not integers or SCALARS[left] != SCALARS[right]:
            return MISMATCH
        return SAME if "oid" in (left, right) else NOTE
    if isinstance(left, str) or isinstance(right, str):
        return MISMATCH
    if "delta_any" in (left[0], right[0]):
        return SAME if left[0].startswith("delta") and right[0].startswith("delta") else MISMATCH
    if left[0] != right[0] or len(left[1]) != len(right[1]):
        return MISMATCH
    return max([SAME] + [compare_atoms(a, b) for a, b in zip(left[1], right[1])])


def compare_sequences(left, right):
    if len(left) != len(right):
        return MISMATCH
    return max([SAME] + [compare_atoms(a, b) for a, b in zip(left, right)])


def canonical(name):
    """A member name without the prefix that tells a member or its getter: `m_cellId`, `getCellId`."""
    return re.sub(r"^(?:m_|get(?=[A-Z]))", "", name).replace("_", "").lower()


def displaced(left, right):
    """Whether a name of one list has another place in the other, or `None` if both lists agree.

    Two values of the same width may trade places without a trace in the types. `False` means that
    names differ, but none of them is known to have moved: a rename. A `None` name matches any other.
    """
    differing = [(a, b) for a, b in zip(left, right) if a != b and None not in (a, b)]
    if not differing:
        return None
    return any(a in right or b in left for a, b in differing)


def compare_names(left, right):
    """Compares which members two equal sequences of values belong to.

    `NOTE` means that a member was renamed in place, `MISMATCH` that members changed places.
    """
    ours, theirs = _members(left), _members(right)
    if [len(leaves) for _, leaves in ours] != [len(leaves) for _, leaves in theirs]:
        # Only one side wraps these values in a struct, so compare the innermost names.
        ours, theirs = _innermost(left), _innermost(right)
    moved = displaced([name for name, _ in ours], [name for name, _ in theirs])
    if moved:
        return MISMATCH
    worst = SAME if moved is None else NOTE
    for (_, mine), (_, other) in zip(ours, theirs):
        if any(leaf.path for leaf in mine + other):
            worst = max(worst, compare_names(mine, other))
        elif not isinstance(mine[0].atom, str) and not isinstance(other[0].atom, str):
            worst = max(worst, compare_names(mine[0].atom[1], other[0].atom[1]))
    return worst


def _members(leaves):
    """Groups leaves by the outermost member they belong to: `(name, leaves within it)`."""
    groups, last = [], None
    for leaf in leaves:
        step = leaf.path[0] if leaf.path else None
        if step is None or step != last:
            groups.append((canonical(step[1]) if step and step[0] else None, []))
        groups[-1][1].append(Leaf(leaf.path[1:], leaf.atom))
        last = step
    return groups


def _innermost(leaves):
    found = []
    for leaf in leaves:
        names = [canonical(member) for owner, member in leaf.path if owner]
        found.append((names[-1] if names else None, [Leaf((), leaf.atom)]))
    return found


def show_names(leaves):
    """The members that a sequence of values belongs to, such as `q.x, q.y, v.x`."""
    shown = []
    for leaf in leaves:
        name = ".".join(member for _, member in leaf.path)
        if not isinstance(leaf.atom, str) and any(inner.path for inner in leaf.atom[1]):
            name += "[%s]" % show_names(leaf.atom[1])
        shown.append(name or "value")
    return ", ".join(shown)
