#!/usr/bin/env python3
"""Checks that every page and script of herder.sh runs only code from this repository.

    scripts/site-scripts.py [directory, default site]    # `ci` runs it
    scripts/site-scripts.py --self-test

A page may load a script, stylesheet or frame only by a path on herder.sh, and its inline
scripts must be ones listed here. A script file may neither name another site nor load
another script.
"""

import html.parser
import pathlib
import re
import sys

# The saved theme, applied before the page paints.
THEME = (
    'try{var t=localStorage.getItem("herder-theme");'
    "if(t)document.documentElement.dataset.theme=t}catch(e){}"
)
# What a tag loads and runs, or lets restyle the page.
LOADS = {
    "script": "src",
    "iframe": "src",
    "frame": "src",
    "embed": "src",
    "object": "data",
    "base": "href",
}
SCRIPT_FILE = re.compile(
    r"""(?:https?:|wss?:|["'`])//|\bimport\b|importScripts|createElement\(\s*["'`]script"""
    r"""|\beval\b|\bFunction\(|document\.write|innerHTML""",
    re.IGNORECASE,
)


def elsewhere(url):
    """Whether `url` leaves herder.sh, or is code itself (`javascript:`, `data:`)."""
    # A browser drops these characters and reads a backslash as a slash.
    url = re.sub(r"[\t\n\r]", "", url).strip().replace("\\", "/")
    return url.startswith("//") or re.match(r"[a-z][a-z0-9+.-]*:", url, re.IGNORECASE) is not None


class Page(html.parser.HTMLParser):
    def __init__(self):
        super().__init__()
        self.problems = []
        self.inline = None

    def problem(self, text):
        self.problems.append((self.getpos()[0], text))

    def handle_starttag(self, tag, attrs):
        attrs = {name: value or "" for name, value in attrs}
        for name, value in attrs.items():
            if name.startswith("on") or name == "srcdoc":
                self.problem(f"<{tag} {name}> is an inline script")
            elif re.match(r"\s*javascript:", value, re.IGNORECASE):
                self.problem(f"<{tag} {name}> runs a javascript: address")
        url = attrs.get(LOADS.get(tag, ""), "")
        if tag == "link" and set(attrs.get("rel", "").lower().split()) & {
            "stylesheet",
            "preload",
            "modulepreload",
        }:
            url = attrs.get("href", "")
        if elsewhere(url):
            self.problem(f"<{tag}> loads {url}")
        if tag == "script" and "src" not in attrs:
            self.inline = (attrs.get("type", ""), "")

    def handle_data(self, data):
        if self.inline is not None:
            self.inline = (self.inline[0], self.inline[1] + data)

    def handle_endtag(self, tag):
        if tag == "script" and self.inline is not None:
            kind, text = self.inline
            self.inline = None
            if kind != "application/ld+json" and text.strip() != THEME:
                self.problem("an inline script that scripts/site-scripts.py does not list")


def check_page(text):
    page = Page()
    page.feed(text)
    page.close()
    if page.inline is not None:
        page.problem("an inline script that never ends")
    return page.problems


def check_script(text):
    return [
        (number, f"a script file has {found.group(0)!r}")
        for number, line in enumerate(text.splitlines(), 1)
        if (found := SCRIPT_FILE.search(line))
    ]


def check(directory):
    problems = []
    for path in sorted(directory.rglob("*")):
        if path.suffix in (".html", ".htm", ".svg", ".xhtml"):
            found = check_page(path.read_text())
        elif path.suffix in (".js", ".mjs"):
            found = check_script(path.read_text())
        else:
            continue
        problems += [f"{path}:{line}: {text}" for line, text in found]
    return problems


def self_test():
    good = [
        '<script src="main.js" defer></script>',
        f"<script>{THEME}</script>",
        '<script type="application/ld+json">{"url": "https://herder.sh"}</script>',
        '<link rel="stylesheet" href="style.css"><a href="https://github.com">github</a>',
    ]
    bad = [
        '<script src="https://example.com/a.js"></script>',
        '<script src="//example.com/a.js"></script>',
        '<script src="/\\example.com/a.js"></script>',
        '<script src="data:text/javascript,1"></script>',
        "<script>var s=document.createElement('script')</script>",
        f'<script type="module">{THEME};more()</script>',
        "<script>never ends",
        '<iframe src="https://example.com"></iframe>',
        '<link rel="stylesheet" href="https://example.com/a.css">',
        '<base href="https://example.com/">',
        '<img src="a.png" onerror="run()">',
        '<a href="javascript:run()">run</a>',
    ]
    for text in good:
        assert not check_page(text), text
    for text in bad:
        assert check_page(text), text
    assert not check_script('document.querySelector(".toast"); // the toast')
    for text in [
        's.src = "https://example.com/a.js"',
        's.src = "//example.com/a.js"',
        'import("./a.js")',
        'document.createElement("script")',
    ]:
        assert check_script(text), text


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        sys.exit(0)
    root = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else "site")
    if not (root / "index.html").is_file():
        sys.exit(f"{root} has no index.html")
    if problems := check(root):
        sys.exit("\n".join(problems))
