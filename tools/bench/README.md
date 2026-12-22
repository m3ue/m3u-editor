# Benchmarks

Compares two M3U Editor installs (say 0.14.9 and 1.x) on what players load: the Xtream lists,
the guide and the M3U, alone and with many players refreshing at once, and the memory each
container uses. Both scripts are Python standard library only.

- `provider.py`: a deterministic Xtream provider of any size, so both installs import the same
  catalog. The defaults (20,000 live channels, 30,000 movies, 6,000 series and a guide for
  1,500 channels over 2 days) make lists of a large real provider's size: a 12 MB VOD list,
  4 MB of series and a 16 MB guide.
- `bench.py`: `run` measures one install and saves JSON, `compare` prints saved runs side by
  side as a Markdown table.

## Fair runs

A Mac is much faster than most NAS CPUs, so absolute times from one won't match the other.
To keep the comparison fair, and closer to a NAS:

- Run both installs from the same compose file and image setup, with the same limits on the
  `m3u-editor` service, for example:

  ```yaml
  deploy:
    resources:
      limits:
        cpus: '2.0'
        memory: 4G
  ```

- Benchmark one install at a time, with the other stopped.
- Give each the same data (below), and let every sync finish before running.
- Report the ratios between the two, and memory, which travel between machines far better than
  the seconds do. Say what the numbers were measured on.

## Steps

1. Start the provider on the host:

   ```bash
   python3 tools/bench/provider.py --port 8765
   ```

2. In each install, add a source:
   - **Type**: Xtream API, URL `http://host.docker.internal:8765`, any username and password.
   - Turn on importing live, VOD and series, and enable all of them (the bench needs every
     channel in the outputs).
   - Let the sync finish, including the provider's guide (Xtream sources fetch `xmltv.php`).
   - Add a Playlist Auth, for example `bench` / `bench`, assigned to the source. That's the
     Xtream login the bench uses.

3. Run each install (`--restart` gives a cold start):

   ```bash
   python3 tools/bench/bench.py run --name 0.14.9 --url http://localhost:36400 \
     --username bench --password bench --container m3u-editor --restart --out php.json
   python3 tools/bench/bench.py run --name 1.0.0-alpha --url http://localhost:36400 \
     --username bench --password bench --container m3u-editor --restart --out rust.json
   ```

4. Compare:

   ```bash
   python3 tools/bench/bench.py compare php.json rust.json
   ```

`--clients 1,8,24` sets the concurrent refreshes (each player makes 5 requests), `--runs` the
warm runs per list, and `--timeout` how long a request may take before it counts as failed.
