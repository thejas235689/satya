"""Compare semantic evidence from two independently executed benchmark runs."""
import argparse
import json
from pathlib import Path


def sequence(folder):
    result = []
    for path in sorted(folder.glob("*/attempt.json")):
        row = json.loads(path.read_text())
        trace = path.with_name("trace.txt")
        # Simulator timing/performance text and absolute paths vary. The actual
        # request/response records, solver witness and verdict must not vary.
        pins = [line for line in trace.read_text().splitlines()
                if line.split()[:1] in (["REQ"], ["RESP"])] if trace.exists() else []
        result.append({"case": path.parent.name,
                       **{key: row[key] for key in ("seed", "goal", "model_sha256", "vector",
                                                    "verdict", "target_hit")}, "pins": pins})
    if not result:
        raise ValueError(f"no attempt evidence: {folder}")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("original", type=Path)
    parser.add_argument("repeat", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    a, b = sequence(args.original), sequence(args.repeat)
    result = {"same": a == b, "original_attempts": len(a), "repeat_attempts": len(b)}
    with args.out.open("x") as stream:
        json.dump(result, stream, indent=2)
        stream.write("\n")
    print(result)
    return 0 if result["same"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
