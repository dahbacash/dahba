#!/usr/bin/env python3
"""The libraries in Cargo.lock against the RustSec list of known faults.

Runs `cargo audit` (the `cargo-audit` crate) and fails on:
  - a fault that is not accepted below, for that library at that version;
  - a release its authors withdrew. This is how RISC Zero's faulty proof verifier showed up:
    no list of faults had it, its releases were withdrawn;
  - an accepted fault that is no longer found, so the list below does not outlive its reasons;
  - a report that could not be read whole, or that was made without reading the libraries.

A fault is accepted for one version of one library, not for the fault's number: the same fault
in another copy of the library has to be looked at again. DESIGN.md, "Libraries with known
faults", says for each why it reaches no Dahba program.

From the top folder:  python3 .github/library-check.py [another Cargo.lock]
"""

import json
import subprocess
import sys

ACCEPTED = {
    ("RUSTSEC-2023-0071", "rsa", "0.9.10"): "comes with the key-file format of Tor's key store; no RSA private key exists here",
    ("RUSTSEC-2026-0387", "crypto-bigint", "0.5.5"): "the same: it does the arithmetic of `rsa`",
    ("RUSTSEC-2026-0620", "curve25519-dalek", "4.1.3"): "Kaspa's own wallet library, which no Dahba program contains",
    ("RUSTSEC-2026-0459", "libsqlite3-sys", "0.35.0"): "Tor's directory cache; the repaired release needs a newer Tor library",
    ("RUSTSEC-2025-0055", "tracing-subscriber", "0.2.25"): "Kaspa's script builder for browsers",
}

# A report over fewer libraries or a shorter list of faults than this was not made from this project
FEWEST_LIBRARIES = 500
FEWEST_KNOWN_FAULTS = 1000


def check(lock, accepted):
    """Returns what is wrong, as lines. An empty list is a pass."""
    run = subprocess.run(["cargo", "audit", "--json", "--file", lock], capture_output=True, text=True)
    said = run.stderr.strip()
    if said:
        print(said, file=sys.stderr)
    # 0 is no fault found and 1 is some found; anything else is the tool failing
    if run.returncode not in (0, 1):
        return [f"cargo audit ended with {run.returncode}"]
    # The tool goes on without what it could not fetch (the list of withdrawn releases is one such
    # thing) and only says so here
    if any(word in said.lower() for word in ("error", "warning", "couldn't", "could not", "failed")):
        return ["cargo audit could not read everything it needs (its words are above)"]
    try:
        report = json.loads(run.stdout)
        found = {
            (fault["advisory"]["id"], fault["package"]["name"], fault["package"]["version"]): fault["advisory"]["title"]
            for fault in report["vulnerabilities"]["list"]
        }
        notes = report["warnings"]
        withdrawn = sorted({(note["package"]["name"], note["package"]["version"]) for note in notes.get("yanked", [])})
        libraries = report["lockfile"]["dependency-count"]
        known_faults = report["database"]["advisory-count"]
    except (ValueError, KeyError, TypeError) as error:
        return [f"the report of cargo audit could not be read: {error!r}"]

    wrong = []
    if libraries < FEWEST_LIBRARIES or known_faults < FEWEST_KNOWN_FAULTS:
        wrong.append(f"the report covers {libraries} libraries and {known_faults} known faults, too few to be this project's")
    for (fault, library, version), title in sorted(found.items()):
        if (fault, library, version) not in accepted:
            wrong.append(f"{library} {version} has a known fault that is not accepted: {fault}, {title}")
    for library, version in withdrawn:
        wrong.append(f"{library} {version} was withdrawn by its authors")
    for (fault, library, version), why in sorted(accepted.items()):
        if (fault, library, version) in found:
            print(f"accepted: {library} {version}, {fault} ({why})")
        else:
            wrong.append(f"{fault} is accepted for {library} {version}, which is no longer found: take it off the list")

    others = sum(len(listed) for kind, listed in notes.items() if kind != "yanked")
    print(f"{libraries} libraries read against {known_faults} known faults; {others} notes of other kinds (unmaintained, unsound)")
    return wrong


def main():
    lock = sys.argv[1] if len(sys.argv) > 1 else "Cargo.lock"
    wrong = check(lock, ACCEPTED)
    for line in wrong:
        print(f"FAULT: {line}", file=sys.stderr)
    sys.exit(1 if wrong else 0)


if __name__ == "__main__":
    main()
