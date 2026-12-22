#!/usr/bin/env python3
"""Checks docs/screens.toml against the `// screen: <id>` tags in apple/, linux/ and
crates/herder-web/.

    scripts/screens.py              what the `ci` workflow runs: the file and the tags agree
    scripts/screens.py --self-test  checks the checker on small trees that must and must not
                                    pass (the `ci` workflow runs it too)
    scripts/screens.py --todos      also asks whether each `todo` is still open: Basecamp (the
                                    `basecamp` CLI, logged in) for Linux, GitHub (`gh`) for the
                                    web app; run it locally, CI has no login

AGENTS.md ("Apps") says why the apps keep this list.
"""

import json
import re
import subprocess
import sys
import tempfile
import tomllib
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCREENS = "docs/screens.toml"
BASECAMP_PROJECT = "49114742"
GITHUB_REPO = "herder-sh/herder"

TAG = re.compile(r"^\s*//\s*screen:\s*(\S+)\s*$")
ID = re.compile(r"^[a-z0-9]+(-[a-z0-9]+)*$")
TODO = re.compile(r"^P\d+\.\d+$")
DECLARATION = re.compile(r"\b(?:struct|class|enum|fn|func|impl)\s+([A-Za-z_][A-Za-z0-9_]*)")
# Lines that may sit between a tag and the item it tags.
BETWEEN = re.compile(r"^\s*(//|#\[|#if|@|$)")


@dataclass(frozen=True)
class Column:
    """An app beside Apple: its key in the file, where its tags live, and how to name it."""

    key: str
    top: str
    name: str
    tracker: str


COLUMNS = (
    Column("linux", "linux", "Linux", "Basecamp todo"),
    Column("web", "crates/herder-web", "the web app", "GitHub issue"),
)
IDENT = "[A-Za-z_][A-Za-z0-9_]*"


def check_value(where: str, column: Column, value) -> list[str]:
    """`value` is a tagged item, a todo or an `na`, as the file's header says."""
    key, top = column.key, column.top
    if isinstance(value, str):
        if not re.match(rf"^{re.escape(top)}/.+\.rs:{IDENT}$", value):
            return [f"{where}: `{key}` must be \"{top}/src/<file>.rs:<fn or type>\", not {value!r}."]
    elif isinstance(value, dict) and set(value) == {"todo"}:
        if not TODO.match(str(value["todo"])):
            return [f"{where}: `todo` must be a {column.tracker} code like \"P26.40\", not {value['todo']!r}."]
    elif isinstance(value, dict) and set(value) == {"na"}:
        if not str(value["na"]).strip():
            return [f"{where}: `na` must say why the screen has no place in {column.name}."]
    else:
        return [
            f"{where}: `{key}` must be \"{top}/src/<file>.rs:<item>\", {{ todo = \"P<n>.<m>\" }} "
            "or { na = \"<why>\" }."
        ]
    return []


def check_column(root: Path, column: Column, entries: dict) -> list[str]:
    """The tags under the column's directory and the items the file names for it agree."""
    errors = []
    key = column.key
    found = tags(root, column.top, ".rs")
    for sid, file, line, item in found:
        where = f"{file}:{line}: `// screen: {sid}`"
        if sid not in entries:
            errors.append(f"{where} names no screen in {SCREENS}. Add a [[screen]] with id = \"{sid}\", or fix the id.")
        elif isinstance(entries[sid].get(key), dict) and "na" in entries[sid][key]:
            errors.append(
                f"{where}: {SCREENS} says the screen has no place in {column.name} (`na`). "
                f"Set `{key}` to this item, or drop the tag."
            )
        elif item is None:
            errors.append(f"{where} sits above no fn or type. Put it on the line above the item that builds the screen.")
    for sid, entry in entries.items():
        value = entry.get(key)
        if not isinstance(value, str) or ":" not in value:
            continue
        file, item = value.rsplit(":", 1)
        if not (root / file).is_file():
            errors.append(f"{SCREENS}: screen \"{sid}\" says {key} = \"{value}\", but {file} does not exist.")
        elif not any(t[0] == sid and t[1] == file and t[3] == item for t in found):
            errors.append(
                f"{SCREENS}: screen \"{sid}\" says {key} = \"{value}\", but {file} has no `// screen: {sid}` "
                f"above `{item}`. Add the tag there, or point `{key}` at the item that builds it."
            )
    return errors


def tags(root: Path, top: str, suffix: str):
    """Each tag under `top` as (id, file, line, the item it tags or None)."""
    found = []
    for path in sorted((root / top).rglob(f"*{suffix}")):
        if "target" in path.relative_to(root).parts:
            continue
        lines = path.read_text(encoding="utf-8").splitlines()
        for i, line in enumerate(lines):
            match = TAG.match(line)
            if not match:
                continue
            item = None
            for after in lines[i + 1 :]:
                if BETWEEN.match(after):
                    continue
                declared = DECLARATION.search(after)
                item = declared.group(1) if declared else None
                break
            found.append((match.group(1), path.relative_to(root).as_posix(), i + 1, item))
    return found


def check(root: Path = ROOT) -> tuple[list[str], dict]:
    errors = []
    try:
        screens = tomllib.loads((root / SCREENS).read_text(encoding="utf-8")).get("screen", [])
    except tomllib.TOMLDecodeError as error:
        return [f"{SCREENS}: not valid TOML: {error}"], {}

    entries = {}
    for entry in screens:
        sid = entry.get("id")
        where = f"{SCREENS}: screen {sid!r}"
        if not isinstance(sid, str) or not ID.match(sid):
            errors.append(f"{where}: `id` must be lowercase words joined by `-`, like \"hub-page\".")
            continue
        if sid in entries:
            errors.append(f"{where}: the id is used twice; give each screen its own.")
            continue
        entries[sid] = entry
        if not isinstance(entry.get("name"), str):
            errors.append(f"{where}: add `name`, what people call the screen.")
        if not isinstance(entry.get("apple"), str):
            errors.append(f"{where}: add `apple`, the Swift view type tagged `// screen: {sid}`.")
        for column in COLUMNS:
            errors += check_value(where, column, entry.get(column.key))

    tagged = {}
    for sid, file, line, item in tags(root, "apple", ".swift"):
        where = f"{file}:{line}: `// screen: {sid}`"
        if sid not in entries:
            errors.append(f"{where} names no screen in {SCREENS}. Add a [[screen]] with id = \"{sid}\", or fix the id.")
            continue
        if sid in tagged:
            errors.append(f"{where} is also on {tagged[sid]}. Tag only the view type named by `apple`.")
            continue
        tagged[sid] = f"{file}:{line}"
        apple = entries[sid].get("apple")
        if item != apple:
            errors.append(
                f"{where} sits above {item or 'no type'}, but {SCREENS} says apple = \"{apple}\". "
                "Move the tag to the line above that type, or fix `apple`."
            )
    for sid, entry in entries.items():
        if sid not in tagged and isinstance(entry.get("apple"), str):
            errors.append(
                f"{SCREENS}: screen \"{sid}\" has no tag in apple/. "
                f"Add `// screen: {sid}` on the line above `struct {entry['apple']}`."
            )

    for column in COLUMNS:
        errors += check_column(root, column, entries)
    return errors, entries


def todos(entries: dict, key: str) -> dict[str, list[str]]:
    """Each `todo` code in the `key` column, with the screens that name it."""
    codes = {}
    for sid, entry in entries.items():
        value = entry.get(key)
        if isinstance(value, dict) and "todo" in value:
            codes.setdefault(value["todo"], []).append(sid)
    return codes


def check_todos(entries: dict) -> list[str]:
    """Each Linux `todo` code's Basecamp todo, open: once done, the screen names its Linux item."""
    codes = todos(entries, "linux")
    found = {}
    for status in ([], ["--completed"]):
        result = subprocess.run(
            ["basecamp", "todos", "list", "--in", BASECAMP_PROJECT, "--all", "--json", *status],
            capture_output=True, text=True,
        )
        if result.returncode != 0:
            return [f"basecamp todos list failed (is the basecamp CLI logged in?): {result.stderr.strip()}"]
        data = json.loads(result.stdout)
        for todo in data.get("data", data) if isinstance(data, dict) else data:
            code = todo["title"].split(" ", 1)[0]
            if code in codes:
                found[code] = todo
    errors = []
    for code, ids in sorted(codes.items()):
        todo = found.get(code)
        if todo is None:
            errors.append(f"{code}: no Basecamp todo has this code; create it, or fix the code on {', '.join(ids)}.")
        elif todo.get("completed"):
            errors.append(
                f"{code} is done in Basecamp ({todo['title']}), but {', '.join(ids)} {'still says' if len(ids) == 1 else 'still say'} todo. "
                "Set each to linux = \"linux/src/<file>.rs:<item>\" and tag that item."
            )
    return errors


def check_issues(entries: dict) -> list[str]:
    """Each web `todo` code's GitHub issue, open: once closed, the screen names its web item."""
    errors = []
    for code, ids in sorted(todos(entries, "web").items()):
        result = subprocess.run(
            ["gh", "issue", "list", "--repo", GITHUB_REPO, "--state", "all", "--limit", "20",
             "--search", f'"{code}" in:title', "--json", "number,title,state"],
            capture_output=True, text=True,
        )
        if result.returncode != 0:
            return [f"gh issue list failed (is the gh CLI logged in?): {result.stderr.strip()}"]
        issue = next((i for i in json.loads(result.stdout) if i["title"].split(" ", 1)[0] == code), None)
        if issue is None:
            errors.append(f"{code}: no GitHub issue has this code; create it, or fix the code on {', '.join(ids)}.")
        elif issue["state"] != "OPEN":
            errors.append(
                f"{code} is closed on GitHub (#{issue['number']} {issue['title']}), but {', '.join(ids)} "
                f"{'still says' if len(ids) == 1 else 'still say'} todo. "
                "Set each to web = \"crates/herder-web/src/<file>.rs:<item>\" and tag that item."
            )
    return errors


SELF_TEST_SCREENS = """
[[screen]]
id = "hub"
name = "Hub"
apple = "HubView"
linux = { todo = "P26.1" }
web = "crates/herder-web/src/hub.rs:HubPage"
"""


def self_test() -> list[str]:
    """The check passes a tagged web item, and fails a missing, misplaced or stray web tag."""
    apple = "// screen: hub\nstruct HubView {}\n"
    web = "crates/herder-web/src/hub.rs"
    cases = [
        ("a web tag above the item web names", SELF_TEST_SCREENS, {web: "// screen: hub\npub fn HubPage() {}\n"}, False),
        ("no web tag", SELF_TEST_SCREENS, {web: "pub fn HubPage() {}\n"}, True),
        ("no web file", SELF_TEST_SCREENS, {}, True),
        ("a web tag above another item", SELF_TEST_SCREENS, {web: "// screen: hub\npub fn Other() {}\n"}, True),
        ("no web key", SELF_TEST_SCREENS.replace('web = "crates/herder-web/src/hub.rs:HubPage"\n', ""), {}, True),
        ("a web todo outside P<n>.<m>", SELF_TEST_SCREENS.replace(
            'web = "crates/herder-web/src/hub.rs:HubPage"', 'web = { todo = "#1301" }'), {}, True),
        ("a web tag on an `na` screen", SELF_TEST_SCREENS.replace(
            'web = "crates/herder-web/src/hub.rs:HubPage"', 'web = { na = "device-only" }'),
            {web: "// screen: hub\npub fn HubPage() {}\n"}, True),
        ("a web todo of P40", SELF_TEST_SCREENS.replace(
            'web = "crates/herder-web/src/hub.rs:HubPage"', 'web = { todo = "P40.7" }'), {}, False),
    ]
    errors = []
    for what, screens, files, should_fail in cases:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for path, text in {SCREENS: screens, "apple/Hub.swift": apple, **files}.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(text, encoding="utf-8")
            found, _ = check(root)
        if should_fail and not found:
            errors.append(f"self-test: {what} should fail the check, but it passed")
        if not should_fail and found:
            errors.append(f"self-test: {what} should pass the check, but got {found}")
    return errors


def main() -> int:
    if "--self-test" in sys.argv[1:]:
        errors = self_test()
        for error in errors:
            print(error, file=sys.stderr)
        if not errors:
            print("screens.py self-test passed.")
        return 1 if errors else 0
    errors, entries = check()
    if "--todos" in sys.argv[1:] and not errors:
        errors = check_todos(entries) + check_issues(entries)
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        print(f"\n{len(errors)} problem(s) with {SCREENS}; AGENTS.md (\"Apps\") says how it is kept.", file=sys.stderr)
        return 1
    summary = []
    for column in COLUMNS:
        level = sum(isinstance(e.get(column.key), str) for e in entries.values())
        todo = len([e for e in entries.values() if isinstance(e.get(column.key), dict) and "todo" in e[column.key]])
        summary.append(f"{level} in {column.name} with {todo} to do")
    print(f"{SCREENS}: {len(entries)} screens, {'; '.join(summary)}.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
