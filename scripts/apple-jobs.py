#!/usr/bin/env python3
"""Checks that each job of the `apple` workflow that restores the bindings starts only when
they are there: `bindings` built them, or the cache had them already.

`needs.bindings.result != 'cancelled'` does not do: it holds for a `bindings` job no macOS
runner took, and each job behind it then waits for a runner only to find no bindings.
"""

import re
import sys
from pathlib import Path

WORKFLOW = Path(__file__).resolve().parent.parent / ".github/workflows/apple.yml"
GUARD = "(needs.bindings.result == 'success' || needs.key.outputs.hit == 'true')"
# How a job takes the bindings.
UNPACK = 'tar -xf "$RUNNER_TEMP/bindings.tar"'
# Shards of a job that has the guard, which they need to have succeeded.
BEHIND = {"ios": "needs.ios-build.result == 'success'"}

# "name", "its lines", "name", "its lines", ...
parts = re.split(r"^  ([\w-]+):\n", WORKFLOW.read_text().split("\njobs:\n")[1], flags=re.M)[1:]
jobs = {
    name: body for name, body in zip(parts[::2], parts[1::2]) if UNPACK in body
}
if not jobs:
    sys.exit(f"{WORKFLOW.name}: no job restores the bindings; does this check still read it?")
bad = [name for name, body in jobs.items() if BEHIND.get(name, GUARD) not in body]
for name in bad:
    print(f"{WORKFLOW.name}: `{name}` restores the bindings, so its `if` needs {BEHIND.get(name, GUARD)}")
sys.exit(bool(bad))
