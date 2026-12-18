"""The mapping an EPG map run hands the worker (epg.map-channels), one line per field, with the
batch uuid, the start time and the queue time masked (they differ between runs)."""

import json
import sys

with open(sys.argv[1]) as handle:
    lines = [line for line in handle if line.startswith("{")]
for line in lines:
    data = json.loads(line)
    for section in ("options", "context"):
        for key in ("batch_no", "start", "queued_at"):
            if key in data.get(section, {}):
                data[section][key] = "*"
    for key in sorted(data):
        print(f"{key}\t{json.dumps(data[key], sort_keys=True)}")
print(f"queued\t{len(lines)}")
