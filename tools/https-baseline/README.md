# Capture HTTPS startup baselines

Use a paired Hestia CLI build with release timing enabled. The capture runs
host status and an app list with artwork in fresh client processes. Use the
same host revision, client, and app library across LAN and WAN samples.
Supply the measured RTT for each run.

~~~bash
python3 tools/https-baseline/capture.py YOUR_HOST_ID \
  --route lan --rtt-ms 2 --runs 5 \
  --client-revision CLIENT_REVISION --host-revision HOST_REVISION > lan.json
~~~

Run again on the WAN path with the matching route label and RTT. Use
`--hestia` for an unpacked CLI and `--data-dir` for a separate pairing
directory.

Supply `--app APP` to also stream that app for five seconds at 1080p60
and count frames. Add `--stream-only` to collect just that workload when
you need RTSP and first-frame timings separately from status and artwork.
Compare two stream-only captures, or two captures with the default status
and artwork workloads. The report records whether the paired request launched
or resumed the app. To collect repeated fresh launches, start with the
test app stopped and add `--quit-after`. First-frame timing measures when
video is ready for decoding. Stream samples include address resolution,
TCP connection time including any refusal backoff, RTSP request and reply
time, and decoder preparation. A timed-out run keeps the measurements
recorded before the timeout.

The JSON keeps request phases and counts, individual run status, and
median and p95 timings. It omits console output, host addresses, and app
names. The command returns a failure status when a run produces missing
or unsuccessful timing data, while keeping the collected samples.

~~~bash
cd tools/https-baseline
python3 -m unittest -v
~~~

## Compare two CLI builds

Supply both CLI paths and their revisions to alternate builds within each
workload on the same paired host and route.

~~~bash
python3 tools/https-baseline/capture.py YOUR_HOST_ID \
  --hestia ./hestia-after --client-revision AFTER_REVISION \
  --baseline-hestia ./hestia-before --baseline-client-revision BEFORE_REVISION \
  --data-dir "PROFILE_DIR" --host-revision HOST_REVISION \
  --route lan --rtt-ms 2 --runs 6 > lan-matched.json
~~~

Use the paired data directory from the CLI's identity command or set
`HESTIA_DATA_DIR`. Each build uses its own temporary copy of the pairing
and stream settings.

The first iteration runs the baseline before the candidate for each
workload. The second reverses that order. The report includes each
build's raw samples, workload median and p95, and per-workload median TLS
handshakes, reused HTTP exchanges, and stale reconnects. Use a fresh app
launch on every trial with `--quit-after`, or leave the app running for a
resume comparison.

Both captures remain in the report if a workload fails or the artwork
coverage or launch/resume cohorts differ. The command exits with a
comparison error in that case. To compare two separate single-build
reports from the same route and host revision, run
`python3 tools/https-baseline/compare.py before.json after.json`.
