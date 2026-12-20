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
and count frames. The report records whether the paired request launched
or resumed the app. To collect repeated fresh launches, start with the
test app stopped and add `--quit-after`. First-frame timing measures when
video is ready for decoding.

The JSON keeps request phases and counts, individual run status, and
median and p95 timings. It omits console output, host addresses, and app
names. The command returns a failure status when a run produces missing
or unsuccessful timing data, while keeping the collected samples.

~~~bash
cd tools/https-baseline
python3 -m unittest -v
~~~
