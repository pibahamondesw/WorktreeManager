import argparse
import json
import os
from pathlib import Path

PLATFORM_NAMES = {"linux": "Linux", "macos": "macOS"}
# GitHub keeps 10 errors per step, and the step's own exit code takes one.
MAX_ANNOTATIONS = 9


def line_ranges(lines):
    ranges = []
    for line in sorted(lines):
        if ranges and line == ranges[-1][1] + 1:
            ranges[-1][1] = line
        else:
            ranges.append([line, line])
    return ranges


def uncovered_ranges(report):
    return [
        (path, start, end)
        for path, stats in sorted(report["src_stats"].items())
        for start, end in line_ranges(stats["violation_lines"])
    ]


def describe(start, end):
    return str(start) if start == end else f"{start}-{end}"


def describe_by_file(uncovered):
    files = {}
    for path, start, end in uncovered:
        files.setdefault(path, []).append(describe(start, end))
    return [(path, ", ".join(ranges)) for path, ranges in files.items()]


def escape_message(value):
    return value.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def escape_property(value):
    return escape_message(value).replace(":", "%3A").replace(",", "%2C")


def annotation(uncovered_range, title, message):
    path, start, end = uncovered_range
    return (
        f"::error file={escape_property(path)},line={start},endLine={end},"
        f"title={escape_property(title)}::{escape_message(message)}"
    )


def annotations(uncovered, title, note):
    fits = len(uncovered) <= MAX_ANNOTATIONS
    individual = uncovered if fits else uncovered[: MAX_ANNOTATIONS - 1]
    remaining = uncovered[len(individual) :]
    result = [
        annotation(item, title, f"No test covers {item[0]}:{describe(*item[1:])}.{note}") for item in individual
    ]
    if remaining:
        listing = "\n".join(f"{path}: {ranges}" for path, ranges in describe_by_file(remaining))
        result.append(annotation(remaining[0], title, f"{len(remaining)} more uncovered ranges:{note}\n{listing}"))
    return result


def summary(uncovered, title, note):
    files = "\n".join(f"- `{path}`: {ranges}" for path, ranges in describe_by_file(uncovered))
    return f"### {title}\n\n{note.strip()}\n\n{files}\n"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("report", type=Path)
    parser.add_argument("platform", choices=PLATFORM_NAMES)
    parser.add_argument("--tests-failed", action="store_true")
    args = parser.parse_args()
    uncovered = uncovered_ranges(json.loads(args.report.read_text()))
    if not uncovered:
        return
    title = f"Rust lines not covered on {PLATFORM_NAMES[args.platform]}"
    note = " Tests also failed, which can leave lines uncovered: fix them first." if args.tests_failed else ""
    print("\n".join(annotations(uncovered, title, note)))
    with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as output:
        output.write(summary(uncovered, title, note))


if __name__ == "__main__":
    main()
