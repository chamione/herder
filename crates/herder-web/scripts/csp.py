"""Adds the release build's Content-Security-Policy to the page trunk staged.

trunk runs this after each build (Trunk.toml). A release build gets the policy as a <meta> tag,
because herder.sh is GitHub Pages, which sets no headers. trunk's loader is the page's only
inline script, so the policy allows it by its hash and no other inline script. A debug build
stays without one: `trunk serve` injects its own live-reload script.
"""

import base64
import hashlib
import html.parser
import os
import pathlib
import re
import sys

if os.environ.get("TRUNK_PROFILE") != "release":
    sys.exit(0)

page = pathlib.Path(os.environ["TRUNK_STAGING_DIR"], "index.html")
page_html = page.read_text()


class Scripts(html.parser.HTMLParser):
    """The text of each inline script, exactly as the browser hashes it."""

    def __init__(self):
        super().__init__(convert_charrefs=False)
        self.inline = []
        self.current = None

    def handle_starttag(self, tag, attrs):
        if tag == "script" and "src" not in dict(attrs):
            self.current = []

    def handle_data(self, data):
        if self.current is not None:
            self.current.append(data)

    def handle_endtag(self, tag):
        if tag == "script" and self.current is not None:
            self.inline.append("".join(self.current))
            self.current = None


parser = Scripts()
parser.feed(page_html)
scripts = parser.inline
if len(scripts) != 1:
    sys.exit(f"expected trunk's loader as the only inline script, found {len(scripts)}")
digest = base64.b64encode(hashlib.sha256(scripts[0].encode()).digest()).decode()
policy = "; ".join(
    [
        "default-src 'self'",
        "connect-src 'self' wss: https: ws://localhost:* ws://127.0.0.1:*",
        f"script-src 'self' 'wasm-unsafe-eval' 'sha256-{digest}'",
        "style-src 'self'",
        # A message's images and an artifact's file are shown from the bytes the machine sent;
        # an artifact with a public link is shown as the hub's preview page of it.
        "img-src 'self' blob:",
        "media-src 'self' blob:",
        "frame-src https:",
        "base-uri 'none'",
        "form-action 'none'",
    ]
)
meta = f'<meta http-equiv="Content-Security-Policy" content="{policy}" />'
# Before anything it governs: the policy applies only to what follows it.
page_html, count = re.subn(r'(<meta charset="utf-8" />)', rf"\1\n    {meta}", page_html, count=1)
if count != 1:
    sys.exit("index.html has no <meta charset> to put the policy after")
page.write_text(page_html)
