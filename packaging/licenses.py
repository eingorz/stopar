#!/usr/bin/env python3
"""Writes the licences of all Rust crates in the programs into one file, and fails when one is not permissive.

Usage: licenses.py OUTPUT. It needs only cargo and the downloaded crates.
"""

import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGET = "x86_64-unknown-linux-gnu"
PROGRAMS = {"stopar", "stopar-mcp", "stopar-lua", "stopar-helper"}
# In the order in which they are chosen when a crate offers more of them. MPL-2.0 covers only the files of the crate
# itself, whose source is at the link in the list.
ALLOWED = [
    "MIT",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Zlib",
    "0BSD",
    "BSL-1.0",
    "CC0-1.0",
    "Unlicense",
    "Unicode-3.0",
    "MPL-2.0",
]
NAMES = ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE")
MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE."""


def choose(expression):
    """The licences under which the crate is used, or None when one of them is not allowed."""
    tokens = re.findall(r"\(|\)|[^\s()]+", expression.replace("/", " OR "))

    def either():
        found = [both()]
        while tokens and tokens[0] == "OR":
            tokens.pop(0)
            found.append(both())
        usable = [f for f in found if f]
        return min(usable, key=lambda f: max(ALLOWED.index(name) for name in f)) if usable else None

    def both():
        found = [one()]
        while tokens and tokens[0] == "AND":
            tokens.pop(0)
            found.append(one())
        return sorted(set().union(*found)) if all(found) else None

    def one():
        token = tokens.pop(0)
        if token == "(":
            inside = either()
            assert tokens.pop(0) == ")", expression
            return inside
        if tokens and tokens[0] == "WITH":
            tokens.pop(0)
            token += " WITH " + tokens.pop(0)
        return [token] if token in ALLOWED else None

    result = either()
    assert not tokens, expression
    return result


def linked(metadata):
    """Crates that end up in the programs: everything but tools for building and testing."""
    packages = {p["id"]: p for p in metadata["packages"]}
    nodes = {n["id"]: n for n in metadata["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] in PROGRAMS and p["source"] is None]
    assert len(todo) == len(PROGRAMS)
    seen = set()
    while todo:
        now = todo.pop()
        if now not in seen:
            seen.add(now)
            deps = nodes[now]["deps"]
            todo += [d["pkg"] for d in deps if any(kind["kind"] is None for kind in d["dep_kinds"])]
    # Its crate builds the C code of Lua that is linked in.
    seen.update(i for i, p in packages.items() if p["name"] == "lua-src")
    return sorted((p for i, p in packages.items() if i in seen and p["source"]), key=lambda p: (p["name"], p["version"]))


def texts(folder):
    files = sorted(f for f in folder.iterdir() if f.is_file() and f.name.upper().startswith(NAMES))
    return [f.read_text("utf-8", "replace").replace("\r\n", "\n").strip() for f in files]


def main():
    command = ["cargo", "metadata", "--format-version=1", "--frozen", f"--filter-platform={TARGET}"]
    metadata = json.loads(subprocess.run(command, cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout)
    crates = linked(metadata)
    refused = [f"{c['name']} {c['version']}: {c['license']}" for c in crates if not choose(c["license"] or "none")]
    if refused:
        sys.exit("These crates have no permissive licence:\n" + "\n".join(refused))

    users, apache = defaultdict(list), None
    lines, without = [], []
    for crate in crates:
        name, folder = f"{crate['name']} {crate['version']}", Path(crate["manifest_path"]).parent
        where = crate["repository"] or f"https://crates.io/crates/{crate['name']}"
        lines.append(f"{name}: {' AND '.join(choose(crate['license']))}\n  {where}")
        found = texts(folder)
        for text in found:
            users[text].append(name)
            if apache is None and text.startswith("Apache License") and "END OF TERMS" in text:
                apache = text
        if not found:
            without.append((name, crate))
        if crate["name"] == "lua-src":
            source = (folder / "lua-5.3.6/lua.h").read_text()
            notice = source[source.rindex("/****") :]
            users[re.sub(r"^[/* ]+|[*/ ]+$", "", notice, flags=re.M).strip()].append("Lua 5.3.6")
    for name, crate in without:
        for wanted in choose(crate["license"]):
            if wanted == "MIT":
                holders = ", ".join(re.sub(r"\s*<.*?>", "", a) for a in crate["authors"]) or f"the authors of {crate['name']}"
                users[f"MIT License\n\nCopyright (c) {holders}\n\n{MIT}"].append(name)
            elif wanted == "Apache-2.0" and apache:
                users[apache].append(name)
            else:
                sys.exit(f"{name} comes without the text of {wanted}")
    users[f"MIT License\n\nCopyright (c) The Rust Project Contributors\n\n{MIT}"].append("Rust standard library")

    rule = "=" * 80
    out = [
        "Stopar itself is under the MIT licence. Its programs contain the libraries listed here. Where a library offers\n"
        "more licences, the one it is used under is named. The full texts follow.",
        "\n".join([*lines, "Lua 5.3.6: MIT\n  https://www.lua.org", "Rust standard library: MIT\n  https://github.com/rust-lang/rust"]),
    ]
    for text, names in sorted(users.items(), key=lambda item: (-len(item[1]), item[1])):
        out.append(f"{rule}\n{', '.join(names)}\n{rule}\n\n{text}")
    Path(sys.argv[1]).write_text("\n\n".join(out) + "\n", "utf-8")
    print(f"{len(crates)} crates, {len(users)} different texts, {len(without)} crates without a text of their own")


if len(sys.argv) != 2:
    sys.exit(__doc__)
main()
