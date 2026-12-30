"""Reads just enough C++ to tell what a class writes to the wire.

This is no compiler. It finds class bodies, members, typedefs and `Archive::put` overloads by their
text. Whatever it does not understand is reported as `Unresolved`, never guessed or skipped.
"""

import ast
import hashlib
import operator
import os
import re

from . import ProfileError
from .wiretype import BUILTINS, SCALARS, Type, parse_type

SOURCE_SUFFIXES = (".h", ".hpp", ".def", ".cpp")
SKIPPED_DIRECTORIES = {".git", "3rd", "build", "docs", "solaris", "node_modules"}

# Archive wrappers, by the container whose baseline layout they share.
WRAPPERS = {
    "AutoVariable": "AutoVariable",
    "AutoArray": "AutoArray",
    "AutoDeltaVariable": "AutoDeltaVariable",
    "AutoDeltaVariableCallback": "AutoDeltaVariable",
    "AutoDeltaVariableObserver": "AutoDeltaVariable",
    "AutoDeltaVector": "AutoDeltaVector",
    "AutoDeltaVectorObserver": "AutoDeltaVector",
    "AutoDeltaSet": "AutoDeltaSet",
    "AutoDeltaSetObserver": "AutoDeltaSet",
    "AutoDeltaMap": "AutoDeltaMap",
    "AutoDeltaMapObserver": "AutoDeltaMap",
    "AutoDeltaPackedMap": "AutoDeltaMap",
}
PLAIN_WRAPPERS = ("AutoVariable", "AutoDeltaVariable")
STANDARD_CONTAINERS = {
    "std::vector": "vector", "std::set": "vector", "std::deque": "vector",
    "std::map": "map", "std::pair": "pair",
}

_COMMENT_OR_LITERAL = re.compile(
    r"//(?:\\\n|[^\n])*|/\*.*?\*/|\"(?:\\.|[^\"\\\n])*\"|'(?:\\.|[^'\\\n])*'", re.S)
_NAMED_BLOCK = re.compile(rb"\b(class|struct|enum|union|namespace)\s+(\w+)")
_TYPEDEF = re.compile(rb"\btypedef\b[^;{}()]*?\b(\w+)\s*;")
_USING = re.compile(rb"\busing\s+(\w+)\s*=")
_PUT = re.compile(
    rb"\bput\s*\(\s*(?:Archive\s*::\s*)?ByteStream\s*&\s*\w+\s*,\s*([^;{)]*)\)\s*\{")
_LABEL = re.compile(r"^(?:(?:public|private|protected)\s*:\s*)+")
_CONDITION = re.compile(r"^[ \t]*#[ \t]*(ifdef|ifndef|if|elif|else|endif)\b[ \t]*(.*)$", re.M)
_CONDITION_TOKEN = re.compile(r"\s*(?:(&&|\|\||[!()])|(\d+)[uUlL]*\b|([A-Za-z_]\w*))\s*")
_DIMENSIONS = r"((?:\s*\[[^\]]*\])*)"
_GUARD = re.compile(r"_*(INCLUDED|H)_|\w+_(H|DEF|h)_*$")

# The lineage builds for these two platforms, so knowing one macro settles all of them.
WINDOWS = {"WIN32", "_WIN32", "PLATFORM_WIN32"}
LINUX = {"linux", "__linux", "__linux__", "LINUX", "PLATFORM_LINUX"}


class Unresolved(ProfileError):
    """A type or declaration whose wire layout cannot be determined."""


def strip_comments(text):
    """Blanks comments, keeping string literals and line structure."""
    def blank(match):
        found = match.group(0)
        return found if found[0] in "\"'" else " " + "\n" * found.count("\n")
    return _COMMENT_OR_LITERAL.sub(blank, text)


class _Chain:
    """One `#if` and its `#elif` and `#else` branches."""

    def __init__(self):
        self.taken = False      # A branch before this one is certain to be compiled.
        self.undecided = False  # A branch before this one may be compiled.
        self.active = False     # The current branch: `True`, `False`, or `None` if unknown.
        self.written = False    # Whether the text keeps the directives of this chain.

    def branch(self, condition):
        if self.taken or condition is False:
            self.active = False
        else:
            self.active = None if condition is None or self.undecided else True
            self.taken = condition is True
            self.undecided = self.undecided or condition is None


def preprocess(text, defines):
    """Drops inactive branches. Conditions that `defines` does not decide are left in the text."""
    lines, chains = [], []
    source = text.split("\n")
    at = 0
    while at < len(source):
        line = source[at]
        at += 1
        match = _CONDITION.match(line)
        if not match:
            lines.append(line if all(chain.active is not False for chain in chains) else "")
            continue
        continued = 0
        while line.endswith("\\") and at < len(source):
            line = line[:-1] + " " + source[at]
            at += 1
            continued += 1
        keyword, condition = _CONDITION.match(line).groups()
        condition = condition.strip()
        opening = keyword in ("if", "ifdef", "ifndef")
        if opening:
            chains.append(_Chain())
        elif not chains:
            raise Unresolved("#%s without #if" % keyword)
        chain = chains[-1]
        if keyword == "endif":
            chains.pop()
            kept = line if chain.written else ""
        elif keyword == "else":
            chain.branch(True)
            kept = line if chain.active is None else ""
        else:
            follows = next((other for other in source[at:] if other.strip()), "")
            guard = keyword == "ifndef" and re.match(r"\s*#\s*define\s+%s\b" % re.escape(condition), follows)
            chain.branch(True if guard else _evaluate(keyword, condition, defines))
            kept = line if chain.active is None else ""
            if kept and not opening and not chain.written:
                kept = line.replace("elif", "if", 1)  # The branches before it are gone.
            chain.written = chain.written or bool(kept)
        lines.append(kept if all(outer.active is not False for outer in chains if outer is not chain) else "")
        lines += [""] * continued
    return "\n".join(lines)


def _evaluate(keyword, condition, defines):
    """Whether a condition holds, or `None` if `defines` does not tell."""
    absent = re.match(r"!\s*defined\s*\(?\s*(\w+)\s*\)?$", condition)
    name = condition if keyword == "ifndef" else absent.group(1) if absent else None
    if name and _GUARD.match(name):
        return True
    if keyword in ("ifdef", "ifndef"):
        known = _defined(condition, defines)
        return known if known is None else known == (keyword == "ifdef")
    tokens, at = [], 0
    while at < len(condition):
        match = _CONDITION_TOKEN.match(condition, at)
        if not match:
            return None  # Arithmetic, comparisons and macro calls.
        tokens.append(match.group(1) or match.group(2) or match.group(3))
        at = match.end()
    value, rest = _any_of(tokens, defines)
    return value if not rest else None


def _defined(name, defines):
    if name in defines:
        return defines[name]
    for family, other in ((WINDOWS, LINUX), (LINUX, WINDOWS)):
        if name in family:
            for known in sorted(family | other):
                if known in defines:
                    return defines[known] == (known in family)
    return None


# Three-valued logic: `None` is unknown. Each function returns a value and the tokens after it.


def _any_of(tokens, defines):
    value, tokens = _all_of(tokens, defines)
    while tokens[:1] == ["||"]:
        other, tokens = _all_of(tokens[1:], defines)
        value = True if True in (value, other) else None if None in (value, other) else False
    return value, tokens


def _all_of(tokens, defines):
    value, tokens = _operand(tokens, defines)
    while tokens[:1] == ["&&"]:
        other, tokens = _operand(tokens[1:], defines)
        value = False if False in (value, other) else None if None in (value, other) else True
    return value, tokens


def _operand(tokens, defines):
    head, tokens = tokens[:1], tokens[1:]
    if head == ["!"]:
        value, tokens = _operand(tokens, defines)
        return None if value is None else not value, tokens
    if head == ["("]:
        value, tokens = _any_of(tokens, defines)
        return (value, tokens[1:]) if tokens[:1] == [")"] else (None, ["("])
    if head == ["defined"]:
        name = tokens[1:2] if tokens[:1] == ["("] else tokens[:1]
        rest = tokens[3:] if tokens[:1] == ["("] else tokens[1:]
        return (_defined(name[0], defines), rest) if name else (None, ["defined"])
    if head and head[0].isdigit():
        return int(head[0]) != 0, tokens
    if head and re.match(r"\w", head[0]):
        return _defined(head[0], defines), tokens
    return None, head + tokens


def has_condition(text):
    """Whether preprocessed text depends on a condition that could not be decided."""
    return bool(_CONDITION.search(text))


def matching(text, start):
    """The index of the bracket that closes the one at `start`."""
    pairs = {"{": "}", "(": ")"}
    opening, closing, depth = text[start], pairs[text[start]], 0
    for match in re.finditer(
            r"\"(?:\\.|[^\"\\\n])*\"|'(?:\\.|[^'\\\n])*'|[%s%s]" % (opening, closing), text[start:]):
        if match.group(0) == opening:
            depth += 1
        elif match.group(0) == closing:
            depth -= 1
            if not depth:
                return start + match.start()
    raise Unresolved("unbalanced %s" % opening)


def statements(body):
    """Splits a block into `(statement, conditional)`. Nested blocks keep their text.

    A statement is conditional if it depends on a preprocessor condition that was not decided.
    """
    found, start, at = [], 0, 0
    parentheses = depth = 0
    crossed = False
    while at < len(body):
        char = body[at]
        if char == "#":
            end = body.find("\n", at)
            end = len(body) if end < 0 else end
            directive = _CONDITION.match(body[at:end])
            fresh = not _LABEL.sub("", body[start:at].strip())
            if directive:
                depth += directive.group(1).startswith("if") - (directive.group(1) == "endif")
                crossed = crossed or not fresh
            if fresh:
                start = end + 1
            if fresh or directive:
                at = end + 1
                continue
        if char in "\"'":
            literal = _COMMENT_OR_LITERAL.match(body, at)
            at = literal.end() if literal else at + 1
            continue
        parentheses += (char == "(") - (char == ")")
        ended = None
        if char == "{":
            at = matching(body, at)
            head = _LABEL.sub("", body[start:at].strip())
            if not re.match(r"(typedef\b|class\b|struct\b|enum\b|union\b)", head):
                ended = body[start:at + 1]
        elif char == ";" and not parentheses:
            ended = body[start:at]
        if ended is not None:
            if ended.strip():
                found.append((ended.strip(), crossed or depth > 0))
            start, crossed = at + 1, False
        at += 1
    return found


def split_top_level(text, separator=","):
    parts, depth, start = [], 0, 0
    for at, char in enumerate(text):
        if char in "<([{":
            depth += 1
        elif char in ">)]}":
            depth -= 1
        elif char == separator and not depth:
            parts.append(text[start:at])
            start = at + 1
    return parts + [text[start:]]


def _valid_method_suffix(between):
    """Whether `between` (after parameter `)` and before `{`) holds only valid C++ method
    specifiers (`const`, `volatile`, balanced `noexcept(...)`/`throw(...)`, `override`, `final`)
    optionally followed by a constructor member-initializer list (`:...`)."""
    at, length = 0, len(between)
    while at < length:
        while at < length and between[at].isspace():
            at += 1
        if at >= length or between[at] == ":":
            return True
        word = re.match(r"[A-Za-z_]\w*", between[at:])
        if not word:
            return False
        token = word.group(0)
        at += len(token)
        if token in ("const", "volatile", "override", "final"):
            continue
        if token in ("noexcept", "throw"):
            probe = at
            while probe < length and between[probe].isspace():
                probe += 1
            if probe < length and between[probe] == "(":
                at = matching(between, probe) + 1
            elif token == "throw":
                return False
            continue
        return False
    return True


def _c_div(left, right):
    if right == 0:
        raise ZeroDivisionError("division by zero")
    quotient = abs(left) // abs(right)
    return -quotient if (left < 0) ^ (right < 0) else quotient


def _c_mod(left, right):
    if right == 0:
        raise ZeroDivisionError("modulo by zero")
    return left - _c_div(left, right) * right


_OPERATORS = {ast.Add: operator.add, ast.Sub: operator.sub, ast.Mult: operator.mul,
              ast.Div: _c_div, ast.Mod: _c_mod, ast.LShift: operator.lshift, ast.BitOr: operator.or_}


def evaluate(text):
    """Evaluates signed integer arithmetic such as `4 * 1024`, or returns `None`.

    Expressions mixing unsigned literal suffixes (`u`/`U`) with subtraction, negation, division or
    modulo are left unresolved because C++ usual arithmetic conversions depend on target widths.
    """
    has_unsigned = bool(re.search(r"\b(?:0[xX][0-9a-fA-F]+|\d+)[uUlL]*[uU][uUlL]*\b", text))
    if has_unsigned and any(op in text for op in ("-", "/", "%")):
        return None
    text = re.sub(r"\b(0[xX][0-9a-fA-F]+|\d+)[uUlL]+\b", r"\1", text)

    def value(node):
        if isinstance(node, ast.Constant) and type(node.value) is int:
            return node.value
        if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.USub):
            return -value(node.operand)
        if isinstance(node, ast.BinOp) and type(node.op) in _OPERATORS:
            return _OPERATORS[type(node.op)](value(node.left), value(node.right))
        raise ValueError(text)

    try:
        return value(ast.parse(text.strip(), mode="eval").body)
    except (SyntaxError, ValueError, ZeroDivisionError):
        return None


class Block:
    """A class, struct or namespace body."""

    def __init__(self, name, body, bases, path):
        self.name = name
        self.path = path
        self.bases = bases
        self.members = {}
        self.dimensions = {}      # The extents of each member that is an array, as they are written.
        self.typedefs = {}
        self.enums = set()
        self.getters = {}
        self.conditional = set()  # Names whose declaration depends on an undecided condition.
        for statement, conditional in statements(body):
            names = self._declare(_LABEL.sub("", statement))
            if conditional:
                self.conditional.update(names)

    def settled(self, name):
        """Fails if it is unknown which declaration of `name` is compiled."""
        if name in self.conditional:
            raise Unresolved("%s::%s depends on an unknown preprocessor condition" % (self.name, name))

    def _declare(self, statement):
        """Records what a statement declares, and returns the names."""
        if statement.startswith("typedef"):
            match = re.match(r"typedef\s+(.*?)\b(\w+)$", statement, re.S)
            if match and "{" not in statement and "(" not in statement:
                self.typedefs[match.group(2)] = match.group(1)
                return [match.group(2)]
            return []
        match = re.match(r"using\s+(\w+)\s*=\s*(.+)$", statement, re.S)
        if match:
            self.typedefs[match.group(1)] = match.group(2)
            return [match.group(1)]
        match = re.match(r"enum(?:\s+class|\s+struct)?\s+(\w+)\s*(?::\s*([\w\s:]+?))?\s*\{", statement)
        if match:
            self.enums.add(match.group(1))
            if match.group(2):
                self.typedefs[match.group(1)] = match.group(2)
            return [match.group(1)]
        if re.match(r"(class|struct|union|enum|friend|template)\b", statement):
            return []
        function = re.match(r"([^(]*?)\b(\w+)\s*\(", statement, re.S)
        if function and "=" not in function.group(1):
            returned = re.sub(r"\b(virtual|inline|static|explicit)\b", " ", function.group(1)).strip()
            if returned:
                self.getters.setdefault(function.group(2), returned)
            return [function.group(2)]
        statement = re.sub(r"\b(mutable|static|volatile|inline)\b", " ", statement)
        declarators = split_top_level(statement)
        first = re.match(r"^(.+?[\s>*&])(\w+)%s\s*(?:=.*)?$" % _DIMENSIONS, declarators[0].strip(), re.S)
        if not first:
            return []
        kind = first.group(1).strip()
        names = [first.group(2)]
        self._member(first.group(2), kind, first.group(3))
        for other in declarators[1:]:
            match = re.match(r"^\s*([*&\s]*)(\w+)%s" % _DIMENSIONS, other)
            if match:
                self._member(match.group(2), kind.rstrip("*& ") + match.group(1).strip(), match.group(3))
                names.append(match.group(2))
        return names

    def _member(self, name, kind, dimensions):
        self.members[name] = kind
        if dimensions:
            self.dimensions[name] = re.findall(r"\[([^\]]*)\]", dimensions)

    def extents(self, name):
        """The number of elements in each dimension of a member, none if it is not an array."""
        found = []
        for text in self.dimensions.get(name, ()):
            extent = evaluate(text)
            if extent is None or extent < 1:
                raise Unresolved("cannot tell the extent [%s] of the array %s::%s" % (text, self.name, name))
            found.append(extent)
        return found


class SourceTree:
    """The sources of one repository, indexed by the names they declare."""

    def __init__(self, root, prefer=(), defines=None):
        nested = os.path.join(root, "src")
        self.root = nested if os.path.isdir(os.path.join(nested, "engine")) else root
        if not os.path.isdir(os.path.join(self.root, "engine")):
            raise ProfileError("%s has no SWG source tree (expected engine/ or src/engine/)" % root)
        self.prefer = tuple(prefer)
        self.defines = {"_DEBUG": False, "DEBUG": False, "_MFC_VER": False, "__cplusplus": True}
        self.defines.update(defines or {})
        self._raw, self._clean, self._blocks, self._undecided = {}, {}, {}, {}
        self._by_name, self._declares, self._typedefs, self._puts = {}, {}, {}, {}
        self._used = set()
        self._index()

    def _index(self):
        for directory, directories, files in os.walk(self.root):
            directories[:] = sorted(d for d in directories if d not in SKIPPED_DIRECTORIES)
            for name in sorted(files):
                if name.endswith(SOURCE_SUFFIXES) and "/include/" not in directory:
                    path = os.path.relpath(os.path.join(directory, name), self.root)
                    self._index_file(path, name)

    def _index_file(self, path, name):
        with open(os.path.join(self.root, path), "rb") as source:
            raw = source.read()
        self._raw[path] = raw
        self._by_name.setdefault(name, []).append(path)
        if not name.endswith(".cpp"):
            for match in _NAMED_BLOCK.finditer(raw):
                self._note(self._declares, match.group(2), path)
            for pattern in (_TYPEDEF, _USING):
                for match in pattern.finditer(raw):
                    self._note(self._typedefs, match.group(1), path)
        if b"ByteStream" in raw:
            for match in _PUT.finditer(raw):
                parameter = re.sub(r"\w+\s*$", "", match.group(1).decode("latin-1").strip())
                try:
                    kind = str(parse_type(parameter)).rstrip("*")
                except ValueError:
                    continue
                self._note(self._puts, kind, path)

    @staticmethod
    def _note(index, key, path):
        key = key.decode("latin-1") if isinstance(key, bytes) else key
        paths = index.setdefault(key, [])
        if path not in paths:
            paths.append(path)

    def _rank(self, path):
        for rank, hint in enumerate(self.prefer):
            if hint in path:
                return rank, path
        shared = "/shared/library/" in path or path.startswith("external/ours/")
        return len(self.prefer) + (0 if shared else 1 if "/library/" in path else 2), path

    # -- files

    def file(self, name, contains="", required=True):
        """The best match for a file name."""
        paths = [path for path in self._by_name.get(name, ()) if contains in path]
        if paths:
            return min(paths, key=self._rank)
        if required:
            raise ProfileError("%s: no %s under %s" % (self.root, name, contains or "the tree"))
        return None

    def has(self, path):
        return path in self._raw

    def text(self, path):
        """A file without comments and inactive branches."""
        if path not in self._clean:
            self._used.add(path)
            text = self._raw[path].decode("latin-1").replace("\r\n", "\n")
            self._clean[path] = preprocess(strip_comments(text), self.defines)
        return self._clean[path]

    def conditional(self, path, start, end=None):
        """Whether any of a range of `text(path)` depends on a condition that was not decided."""
        if path not in self._undecided:
            spans, depth, text = [], 0, self.text(path)
            for match in _CONDITION.finditer(text):
                if match.group(1).startswith("if"):
                    if not depth:
                        spans.append([match.start(), len(text)])
                    depth += 1
                elif match.group(1) == "endif":
                    depth -= 1
                    if not depth:
                        spans[-1][1] = match.end()
            self._undecided[path] = spans
        end = start if end is None else end
        return any(first <= end and start < last for first, last in self._undecided[path])

    def settled(self, what, path, start, end=None):
        """Fails if it is unknown whether a range of `text(path)`, which defines `what`, is compiled."""
        if self.conditional(path, start, end):
            raise Unresolved("%s depends on an unknown preprocessor condition in %s" % (what, path))

    def digest(self):
        """Identifies the content of every file that contributed to a profile."""
        digest = hashlib.sha256()
        for path in sorted(self._used):
            digest.update(path.encode() + b"\0" + self._raw[path] + b"\0")
        return digest.hexdigest()

    # -- declarations

    def block(self, name, contains=""):
        """The class, struct or namespace called `name`, or `None`."""
        key = (name, contains)
        if key not in self._blocks:
            self._blocks[key] = self._find_block(name, contains)
        return self._blocks[key]

    def _find_block(self, name, contains):
        simple = name.rpartition("::")[2]
        pattern = re.compile(
            r"\b(?:class|struct|namespace)\s+%s\b\s*(?:final\s*)?(?::(?!:)([^;{]*))?\{" % re.escape(simple))
        for path in sorted(self._declares.get(simple, ()), key=self._rank):
            if contains not in path:
                continue
            text = self.text(path)
            match = pattern.search(text)
            if match:
                self.settled(name, path, match.start(), match.end())
                opening = match.end() - 1
                bases = [re.sub(r"\b(public|private|protected|virtual)\b", "", base).strip()
                         for base in split_top_level(match.group(1) or "") if base.strip()]
                return Block(name, text[opening + 1:matching(text, opening)], bases, path)
        return None

    def subclasses(self, base, contains):
        """Names of the classes that derive from `base` directly."""
        pattern = re.compile(r"\bclass\s+(\w+)\s*:[^;{]*\bpublic\s+%s\b[^;{]*\{" % re.escape(base))
        needle, found = base.encode(), set()
        for path, raw in self._raw.items():
            if contains in path and path.endswith(".h") and needle in raw:
                found.update(pattern.findall(self.text(path)))
        return sorted(found)

    def ancestry(self, block):
        """The class and its known base classes, nearest first."""
        chain, pending = [], [block]
        while pending:
            current = pending.pop(0)
            chain.append(current)
            for base in current.bases:
                parent = self.block(base) if re.match(r"^[\w:]+$", base) else None
                if parent and parent not in chain and parent not in pending:
                    pending.append(parent)
        return chain

    def scopes(self, block):
        """Every class in which `block` looks up a type: its bases, and the class it is nested in."""
        found = self.ancestry(block) if block else []
        outer = block.name.rpartition("::")[0] if block else ""
        owner = self.block(outer) if outer else None
        return found + (self.scopes(owner) if owner else [])

    def functions(self, path, owner, method=r"\w+"):
        """Yields `(name, parameters, conditional, body)` of methods that `path` defines."""
        text = self.text(path)
        for match in re.finditer(r"\b%s\s*::\s*(~?%s)\s*(\()" % (re.escape(owner), method), text):
            closing = matching(text, match.start(2))
            opening = text.find("{", closing)
            between = text[closing + 1:opening]
            if opening < 0 or ";" in between or not _valid_method_suffix(between):
                continue
            yield (match.group(1), text[match.start(2) + 1:closing],
                   self.conditional(path, match.start(), opening),
                   text[opening + 1:matching(text, opening)])

    # -- types

    def expand(self, kind, scope):
        """Follows typedefs until `kind` is a builtin, a template or a declared type."""
        for _ in range(16):
            name = kind.name
            if name in BUILTINS or name in STANDARD_CONTAINERS or name.rpartition("::")[2] in WRAPPERS:
                return kind, scope
            target, scope_found = self._typedef(name, scope)
            if target is None:
                return kind, scope
            replacement = self._parse(target)
            kind = Type(replacement.name, replacement.args or kind.args,
                        replacement.pointers + kind.pointers)
            scope = scope_found
        raise Unresolved("typedef cycle at %s" % kind)

    def _typedef(self, name, scope):
        outer, _, simple = name.rpartition("::")
        if outer:
            owner = self.block(self._outer_name(outer, scope))
            owners = self.ancestry(owner) if owner else []
        else:
            owners = self.scopes(scope)
        for owner in owners:
            if simple in owner.typedefs:
                owner.settled(simple)
                return owner.typedefs[simple], owner
        if outer:
            return None, scope
        return self._global_typedef(simple), scope

    def _outer_name(self, name, scope):
        """A qualifier may itself be a typedef, such as `Message::ClusterData`."""
        target, _ = self._typedef(name, scope) if scope or "::" in name else (None, None)
        return str(self._parse(target)) if target else name

    def _global_typedef(self, name):
        candidates = {}
        for path in sorted(self._typedefs.get(name, ()), key=self._rank):
            text = self.text(path)
            for match in re.finditer(r"\btypedef\s+([^;{}()]*?)\b%s\s*;" % re.escape(name), text):
                if self._at_file_scope(text, match.start()):
                    self.settled(name, path, match.start(), match.end())
                    candidates.setdefault(re.sub(r"\s+", " ", match.group(1).strip()), path)
            for match in re.finditer(r"\busing\s+%s\s*=\s*([^;]+);" % re.escape(name), text):
                if self._at_file_scope(text, match.start()):
                    self.settled(name, path, match.start(), match.end())
                    candidates.setdefault(re.sub(r"\s+", " ", match.group(1).strip()), path)
        if not candidates:
            return None
        ranked = sorted(candidates, key=lambda target: self._rank(candidates[target]))
        best = self._rank(candidates[ranked[0]])[0]
        rivals = [target for target in ranked if self._rank(candidates[target])[0] == best]
        widths = {BUILTINS.get(str(self._parse(target)), target) for target in rivals}
        if len(widths) > 1:
            raise Unresolved("typedef %s is ambiguous: %s" % (name, ", ".join(rivals)))
        return ranked[0]

    @staticmethod
    def _at_file_scope(text, position):
        """Whether a declaration is outside every class, though perhaps in a namespace."""
        for match in re.finditer(r"\b(?:class|struct|union)\s+\w+[^;{}()]*\{", text[:position]):
            if matching(text, match.end() - 1) > position:
                return False
        return True

    @staticmethod
    def _parse(text):
        try:
            return parse_type(text)
        except ValueError as error:
            raise Unresolved(str(error))

    def member(self, name, block):
        """The declared type of a member, or of its elements if it is an array, and the class that
        declares it."""
        for owner in self.ancestry(block):
            if name in owner.members:
                owner.settled(name)
                return owner.members[name], owner
        raise Unresolved("%s has no member %s" % (block.name, name))

    def put_body(self, name):
        """`Archive::put` for a type: the type as `put` names it, the body, the names of its two
        parameters (the value, then the stream), and its file."""
        simple = name.rpartition("::")[2]
        for key in (name, simple):
            for path in sorted(self._puts.get(key, ()), key=self._rank):
                text = self.text(path)
                for match in re.finditer(
                        r"\bput\s*\(\s*(?:Archive\s*::\s*)?ByteStream\s*&\s*(\w+)\s*,\s*([^;{)]*?)(\w+)\s*\)\s*(\{)",
                        text):
                    if str(self._parse(match.group(2))).rstrip("*") == key:
                        end = matching(text, match.start(4))
                        self.settled("Archive::put for %s" % name, path, match.start(), end)
                        body = text[match.end():end]
                        return key, body, match.group(3), match.group(1), path
        return None


class Layouts:
    """Reduces C++ types to wire types, collecting the layout of every struct on the way."""

    def __init__(self, tree):
        self.tree = tree
        self.structs = {}
        self._pending = set()

    def field(self, name, declared, scope):
        """Describes an archived member such as `Archive::AutoDeltaVariable<int> m_count`."""
        kind, scope = self.tree.expand(self.tree._parse(declared), scope)
        wrapper = kind.name.rpartition("::")[2]
        if wrapper not in WRAPPERS:
            raise Unresolved("%s is not an archived member: %s" % (name, declared))
        container = WRAPPERS[wrapper]
        arity = 2 if container == "AutoDeltaMap" else 1
        if len(kind.args) < arity:
            raise Unresolved("%s lacks template arguments: %s" % (name, declared))
        elements = [self.wire(argument, scope) for argument in kind.args[:arity]]
        resolved = [self.canonical(argument, scope) for argument in kind.args[:arity]]
        wire = elements[0] if container in PLAIN_WRAPPERS else "%s<%s>" % (container, ", ".join(elements))
        return {
            "name": name,
            "cpp_type": str(self.tree._parse(declared)),
            "resolved_type": "%s<%s>" % (container, ", ".join(resolved)),
            "container": container,
            "wire_type": wire,
        }

    def canonical(self, kind, scope):
        """The C++ type with every typedef replaced."""
        kind, scope = self.tree.expand(kind, scope)
        return str(Type(kind.name, [self.canonical(a, scope) for a in kind.args], kind.pointers))

    def wire(self, kind, scope):
        kind, scope = self.tree.expand(kind, scope)
        name = kind.name
        if name in BUILTINS and not kind.pointers:
            return BUILTINS[name]
        if name in STANDARD_CONTAINERS and not kind.pointers:
            arity = 1 if STANDARD_CONTAINERS[name] == "vector" else 2
            elements = [self.wire(argument, scope) for argument in kind.args[:arity]]
            if len(elements) < arity:
                raise Unresolved("%s lacks template arguments" % name)
            return "%s<%s>" % (STANDARD_CONTAINERS[name], ", ".join(elements))
        return self._struct(name, scope)

    def _struct(self, name, scope):
        put = self.tree.put_body(name)
        if put is None and "::" not in name:
            for owner in self.tree.scopes(scope):
                put = put or self.tree.put_body("%s::%s" % (owner.name, name))
        simple = name.rpartition("::")[2]
        if put is None:
            if self._is_enum(name, scope):
                return "i32"  # Unscoped enumerations promote to `int`.
            raise Unresolved("no Archive::put for %s" % name)
        if simple in self.structs or simple in self._pending:
            return self._collapse(simple)
        self._pending.add(simple)
        try:
            self.structs[simple] = self._layout(*put)
        finally:
            self._pending.discard(simple)
        return self._collapse(simple)

    def _collapse(self, simple):
        if simple in ("NetworkId", "CachedNetworkId"):
            fields = self.structs[simple]["fields"]
            if [field["wire_type"] for field in fields] not in (["i64"], ["u64"]):
                raise Unresolved("%s is not eight bytes" % simple)
            return "oid"
        fields = self.structs.get(simple, {}).get("fields") or ()
        # Enumerations and handles write one value, so they need no name of their own.
        if len(fields) == 1 and fields[0]["name"] == "value":
            return fields[0]["wire_type"]
        return simple

    def _is_enum(self, name, scope):
        outer, _, simple = name.rpartition("::")
        if outer:
            owner = self.tree.block(self.tree._outer_name(outer, scope))
            return bool(owner) and simple in owner.enums
        if any(simple in owner.enums for owner in self.tree.scopes(scope)):
            return True
        return any(re.search(r"\benum\s+%s\s*\{" % re.escape(simple), self.tree.text(path))
                   for path in self.tree._declares.get(simple, ()))

    # -- Archive::put bodies

    def _layout(self, name, body, source, stream, path):
        block = self.tree.block(name)
        delegated = re.match(r"^\s*%s\s*\.\s*put\s*\(\s*%s\s*\)\s*;\s*$" % (source, stream), body)
        if delegated:
            simple = name.rpartition("::")[2]
            path = self.tree.file(simple + ".cpp")
            for _, parameters, conditional, method in self.tree.functions(path, simple, "put"):
                if conditional or has_condition(method):
                    raise Unresolved("%s::put depends on an unknown preprocessor condition" % simple)
                stream = re.search(r"(\w+)\s*$", parameters).group(1)
                body, source = method, None
                break
            else:
                raise Unresolved("no %s::put" % simple)
        reader = _PutReader(self, name, block, source, stream)
        return {"declared_in": path, "fields": reader.fields(body)}


MAX_ARRAY_ELEMENTS = 1024


def _repeat(wire, extents):
    """The wire type of an array, whose number of elements is known and not written."""
    total = 1
    for extent in extents:
        total *= extent
        if total > MAX_ARRAY_ELEMENTS:
            raise Unresolved("array of %s has %d elements, exceeding limit %d"
                             % (wire, total, MAX_ARRAY_ELEMENTS))
    for extent in reversed(extents):
        wire = "tuple<%s>" % ", ".join([wire] * extent)
    return wire


def _width(wire, extents):
    """The size in bytes of an array of scalars, or `None` if its elements are something else."""
    width = SCALARS.get(wire)
    for extent in extents if width else ():
        width *= extent
    return width


class _PutReader:
    """Lists the values that one `Archive::put` body writes."""

    def __init__(self, layouts, name, block, source, stream):
        self.layouts, self.name, self.block = layouts, name, block
        self.source, self.stream = source, stream
        self.locals = {}

    def fields(self, body):
        found = []
        at = 0
        while at < len(body):
            match = re.compile(r"\s*(if|else|for|while|switch)?\b", re.S).match(body, at)
            keyword = match.group(1) if match else None
            if keyword in ("for", "while", "switch"):
                raise Unresolved("Archive::put for %s has a %s statement" % (self.name, keyword))
            if keyword == "if":
                condition = body.index("(", at)
                then, at = self._branch(body, matching(body, condition) + 1)
                otherwise = re.compile(r"\s*else\b").match(body, at)
                if otherwise:
                    alternative, at = self._branch(body, otherwise.end())
                    if [f["wire_type"] for f in then] != [f["wire_type"] for f in alternative]:
                        raise Unresolved("Archive::put for %s writes one of two layouts" % self.name)
                    found += then
                else:
                    found += [dict(field, wire_type="optional<%s>" % field["wire_type"])
                              for field in then]
                continue
            end = self._end(body, at)
            statement = body[at:end].strip()
            at = end + 1
            if statement and not statement.startswith("#"):
                found += self._statement(statement)
        return found

    @staticmethod
    def _end(body, at):
        end = body.find(";", at)
        line = re.compile(r"\s*#[^\n]*").match(body, at)
        if line:
            return line.end()
        return len(body) if end < 0 else end

    def _branch(self, body, at):
        while at < len(body) and body[at].isspace():
            at += 1
        if body[at:at + 1] == "{":
            end = matching(body, at)
            return self.fields(body[at + 1:end]), end + 1
        end = self._end(body, at)
        return self.fields(body[at:end + 1]), end + 1

    def _statement(self, statement):
        call = re.match(r"^(?:Archive\s*::\s*)?put\s*\((.*)\)$", statement, re.S)
        if call:
            arguments = [argument.strip() for argument in split_top_level(call.group(1))]
            if arguments[0] != self.stream:
                raise Unresolved("unexpected statement: %s" % statement)
            wire = self._value(arguments[1], array=len(arguments) == 3)
            return [{"name": self._label(arguments[1]), "wire_type": wire}]
        call = re.match(r"^%s\s*\.\s*put\s*\((.*)\)$" % re.escape(self.stream), statement, re.S)
        if call:
            return [self._raw(*[part.strip() for part in split_top_level(call.group(1))])]
        call = re.match(r"^(.+?)\s*(?:\.|->)\s*pack\s*\(\s*%s\s*\)$" % re.escape(self.stream), statement, re.S)
        if call:
            return [{"name": self._label(call.group(1)), "wire_type": "packed"}]
        if re.search(r"\b%s\b" % re.escape(self.stream), statement):
            raise Unresolved("unexpected statement: %s" % statement)
        local = re.match(r"^((?:const\s+)?[\w:]+(?:\s*<.*>)?(?:\s+const)?[\s&*]+)(\w+)\s*(?:[=(].*)?$",
                         statement, re.S)
        if local:
            self.locals[local.group(2)] = local.group(1)
        return []

    def _raw(self, address, size=None):
        """`target.put(&value, size)` copies that many bytes of memory, whatever the type of the value."""
        expression = address.lstrip("& ")
        count = self._size(size)
        element, extents = self._array(expression)
        if extents:
            width = _width(element, extents)
            if count != width or width is None:
                raise Unresolved("raw put of %s bytes of %s, whose byte width is %s, in Archive::put for %s"
                                 % (size, expression, width, self.name))
            wire = _repeat(element, extents)
            return {"name": self._label(expression), "wire_type": wire}
        if expression == self.source:
            if count not in (1, 2, 4, 8):
                raise Unresolved("raw put of %s bytes in Archive::put for %s" % (size, self.name))
            return {"name": "value", "wire_type": "i%d" % (count * 8)}
        wire = self._value(expression)
        width = SCALARS.get(wire)
        if count != width or width is None:
            # The first bytes of a little-endian integer are the integer cut to that width.
            if wire[:1] not in ("i", "u") or width is None or count not in (1, 2, 4) or count > width:
                raise Unresolved("raw put of %s bytes of %s, which is %s, in Archive::put for %s"
                                 % (size, expression, wire, self.name))
            wire = "%s%d" % (wire[0], count * 8)
        return {"name": self._label(expression), "wire_type": wire}

    def _size(self, text):
        """The value of a byte count, or `None` if it is not a number or the size of a scalar or of an
        array of them."""
        given = re.match(r"^(0[xX][0-9a-fA-F]+|[1-9]\d*)[uUlL]*$", text or "")
        if given:
            return int(given.group(1), 0)
        operand = re.match(r"^sizeof\s*\((.*)\)$", text or "", re.S)
        if not operand:
            return None
        element, extents = self._array(operand.group(1).strip())
        if extents:
            return _width(element, extents)
        try:
            wire = self._value(operand.group(1).strip())
        except Unresolved:
            try:
                wire = self.layouts.wire(self.layouts.tree._parse(operand.group(1)), self.block)
            except Unresolved:
                return None
        return SCALARS.get(wire)

    def _label(self, expression):
        expression = re.sub(r"^static_cast\s*<.*?>\s*\((.*)\)$", r"\1", expression, flags=re.S)
        if expression == self.source:
            return "value"
        if self.name.rpartition("::")[2] in ("NetworkId", "CachedNetworkId", "SkillObject"):
            return "value"
        return re.sub(r"\(\s*\)$", "", re.split(r"\.|->|::", expression)[-1].strip()).strip()

    def _declared(self, expression):
        """The class that declares the member an expression names, and the member, or `None`."""
        constant = re.match(r"^(\w+)::(\w+)$", expression)
        if constant:
            owner = self.layouts.tree.block(constant.group(1))
            if owner and constant.group(2) in owner.members:
                owner.settled(constant.group(2))
                return owner, constant.group(2)
        access = re.match(r"^(?:(\w+)\s*(?:\.|->)\s*)?(\w+)$", expression)
        if access and access.group(1) == self.source and self.block and expression not in self.locals:
            return self.layouts.tree.member(access.group(2), self.block)[1], access.group(2)
        return None

    def _array(self, expression):
        """The wire type of the elements of an array member and its extents, or `(None, [])`."""
        try:
            owner, name = self._declared(expression) or (None, None)
        except Unresolved:
            return None, []  # Not a member, so not an array either.
        extents = owner.extents(name) if owner else []
        if not extents:
            return None, []
        return self.layouts.wire(self.layouts.tree._parse(owner.members[name]), owner), extents

    def _value(self, expression, array=False):
        """The wire type of an expression. `array` marks a pointer to values without a count."""
        wire, tree = self.layouts.wire, self.layouts.tree
        cast = re.match(r"^static_cast\s*<(.*?)>\s*\(", expression, re.S)
        if cast:
            return wire(tree._parse(cast.group(1)), self.block)
        if re.match(r"^std::string\s*\(\s*\)$", expression):
            return "string"
        if expression in self.locals:
            return wire(tree._parse(self.locals[expression]), self.block)
        if len(self._array(expression)[1]) > array:
            raise Unresolved("%s is an array, in Archive::put for %s" % (expression, self.name))
        constant = self._declared(expression) if "::" in expression else None
        if constant:
            return wire(tree._parse(constant[0].members[constant[1]]), constant[0])
        access = re.match(r"^(?:(\w+)\s*(?:\.|->)\s*)?(\w+)\s*(\(\s*\))?$", expression)
        if not access or access.group(1) != self.source or self.block is None:
            raise Unresolved("cannot tell the type of %s in Archive::put for %s" % (expression, self.name))
        if not access.group(3):
            declared, owner = tree.member(access.group(2), self.block)
            kind = tree._parse(declared)
            if array:
                return "array<%s>" % wire(Type(kind.name, kind.args), owner)
            return wire(kind, owner)
        if array:
            raise Unresolved("cannot tell the type of the array %s" % expression)
        for owner in tree.ancestry(self.block):
            if access.group(2) in owner.getters:
                owner.settled(access.group(2))
                return wire(tree._parse(owner.getters[access.group(2)]), owner)
        raise Unresolved("%s has no method %s" % (self.block.name, access.group(2)))
