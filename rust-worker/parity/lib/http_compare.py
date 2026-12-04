"""Compare the http suite's responses: identical, or the first differing lines of each.

Usage: http_compare.py <php dir> <rust dir>
"""

import difflib
import os
import sys


def main() -> int:
    php, rust = sys.argv[1], sys.argv[2]
    names = sorted(name for name in os.listdir(php) if name.endswith(".txt"))
    failed = 0
    for name in names:
        left = open(os.path.join(php, name), "rb").read()
        right_path = os.path.join(rust, name)
        right = open(right_path, "rb").read() if os.path.exists(right_path) else b""
        if left == right:
            continue
        failed += 1
        print(f"  DIFFERENT: {name[:-4]}")
        diff = difflib.unified_diff(
            left.decode(errors="replace").splitlines(),
            right.decode(errors="replace").splitlines(),
            "php",
            "rust",
            lineterm="",
            n=1,
        )
        for line in list(diff)[2:14]:
            print(f"    {line[:200]}")
    print(f"  {len(names) - failed} of {len(names)} responses identical")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
