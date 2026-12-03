"""Compare two parity snapshots: identical, or the differing lines (values of `url` fields
hidden, since they carry provider credentials). Usage: diff.py <php> <rust> [max_lines]"""

import json
import sys


def main() -> int:
    php = open(sys.argv[1], encoding="utf-8").read().splitlines()
    rust = open(sys.argv[2], encoding="utf-8").read().splitlines()
    limit = int(sys.argv[3]) if len(sys.argv) > 3 else 10
    if php == rust:
        print(f"  identical ({len(php)} rows)")
        return 0

    print(f"  DIFFERENT: {len(php)} / {len(rust)} rows")
    shown = 0
    for index, (left, right) in enumerate(zip(php, rust)):
        if left == right:
            continue
        table, _, left_row = left.partition("\t")
        _, _, right_row = right.partition("\t")
        try:
            a, b = json.loads(left_row), json.loads(right_row)
            fields = sorted(key for key in set(a) | set(b) if a.get(key) != b.get(key))
            detail = ", ".join(
                f"{key}: {'(hidden)' if key == 'url' else repr(a.get(key))[:50]} != {'(hidden)' if key == 'url' else repr(b.get(key))[:50]}"
                for key in fields
            )
            print(f"  line {index + 1} {table}: {detail}")
        except ValueError:
            print(f"  line {index + 1}:\n    php:  {left[:200]}\n    rust: {right[:200]}")
        shown += 1
        if shown >= limit:
            break
    return 1


if __name__ == "__main__":
    sys.exit(main())
