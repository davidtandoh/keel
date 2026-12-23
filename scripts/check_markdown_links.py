"""Check Keel source links; export modes check the current directory."""

import argparse
import html
import re
import string
import sys
from pathlib import Path
from urllib.parse import unquote, urlsplit


INDEX = Path("docs/specs/README.md")
SECTIONS = {"## Phase 1 review status", "## Ordered Roadmap"}
HEADER = "| # | Specification | Linked ADR | Focus | Status |"
ADR = re.compile(r"\[ADR-([0-9]{4})\]\(\.\./\.\./\.\./adr/\1-[\w-]+\.md\)")
INTRO = "In the full checkout, [infra decisions](../../../adr/README.md)"
# Inline links and images share a destination syntax. For reference links the
# filesystem destination lives in the definition, including on a following line.
START = re.compile(r"\]\(\s*|\[(?:\\.|[^\[\]\\]){1,999}\]:\s*")
ESCAPE = re.compile(r"\\([" + re.escape(string.punctuation) + r"])")


def clear_adr_cells(text):
    """Clear only the decision column of the two monorepo roadmap tables."""
    lines = text.splitlines(keepends=True)
    section = ""
    in_table = False
    for i, line in enumerate(lines):
        stripped = line.rstrip()
        if stripped == "## Shared Invariants":
            break
        if stripped.startswith("#"):
            section = stripped
        if stripped == HEADER and section in SECTIONS:
            in_table = True
        elif not stripped.startswith("|"):
            in_table = False
        elif in_table:
            cells = line.split("|")
            if (
                len(cells) == 7
                and re.fullmatch(r"[0-9]{2}", cells[1].strip())
                and ADR.fullmatch(cells[3].strip())
            ):
                cells[3] = "  "
                lines[i] = "|".join(cells)
    return "".join(lines)


def destination(text, start):
    """Read an angle-bracket path or a bare path with balanced parentheses."""
    if text.startswith("<", start):
        match = re.match(r"<((?:\\.|[^<>\\\n])*)>", text[start:])
        return match[1] if match else ""
    depth = 0
    i = start
    while i < len(text):
        ch = text[i]
        if ch.isspace() or (ch == ")" and depth == 0):
            break
        if ch == "\\" and i + 1 < len(text) and text[i + 1] in string.punctuation:
            i += 2
            continue
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        i += 1
    return text[start:i]


def check(root, standalone):
    if standalone:
        skill = root / "SKILL.md"
        if skill.is_symlink() or not skill.is_file() or not skill.stat().st_size:
            print("Expected a nonempty SKILL.md at the export root", file=sys.stderr)
            return 1
    files = 0
    failures = 0
    for path in sorted(root.rglob("*.md")):
        files += 1
        relative = path.relative_to(root)
        if path.is_symlink():
            raise ValueError(f"Unexpected symlink: {relative}")
        text = path.read_text(encoding="utf-8")
        if relative == INDEX and not standalone:
            text = clear_adr_cells(text)
        # Strip block quote prefixes so multi-line destinations parse the same
        # inside and outside quotes. Preserve line numbers for diagnostics.
        text = re.sub(r"(?m)^(?: {0,3}>[ \t]?)+", "", text)
        for match in START.finditer(text):
            raw = destination(text, match.end())
            url = urlsplit(html.unescape(ESCAPE.sub(r"\1", raw)))
            if url.scheme not in ("", "file") or url.netloc or not url.path:
                continue
            target = (path.parent / unquote(url.path)).resolve()
            if target != root and root not in target.parents:
                line = text.count("\n", 0, match.start()) + 1
                print(
                    f"{relative}:{line}: escaping Markdown link {raw}", file=sys.stderr
                )
                failures += 1
    print(
        f"Checked {files} Markdown files: {failures} escaping links"
        + ("" if standalone else " outside roadmap ADR cells")
    )
    return int(failures != 0)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--standalone", action="store_true")
    modes.add_argument(
        "--prepare-export",
        action="store_true",
        help="normalize the exported index and check the entire tree strictly",
    )
    parser.add_argument(
        "--root",
        type=Path,
        default=None,
        help="override the root directory to scan",
    )
    args = parser.parse_args()
    exporting = args.standalone or args.prepare_export
    if args.root is not None:
        root = args.root.resolve()
    else:
        root = Path.cwd() if exporting else Path(__file__).resolve().parents[1]
    if args.prepare_export:
        index = root / INDEX
        text = index.read_text(encoding="utf-8")
        text = text.replace(INTRO, "In the full checkout, infra decisions", 1)
        index.write_text(clear_adr_cells(text), encoding="utf-8")
    return check(root, exporting)


if __name__ == "__main__":
    sys.exit(main())
