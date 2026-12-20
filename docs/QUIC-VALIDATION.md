# QUIC prototype and validation matrix

The [QUIC media spike](../tools/quic-media-spike/README.md) in
[#96](https://github.com/Open-Pantheon/hestia/pull/96) runs outside the Hestia
workspace. It runs client and server on loopback with Quinn and a pinned
certificate. The documented results cover rejection of an untrusted
certificate, a reliable control exchange alongside 1,100-byte media datagrams
in each direction, and continued exchange after the client switches UDP ports.
The rebind ran on both IPv4 and IPv6 loopback.

Run the spike from the repository root.

~~~sh
cargo run --locked --manifest-path tools/quic-media-spike/Cargo.toml
~~~

Changing the socket on loopback verifies transport behavior. A real network
change also depends on route selection, reachability through NAT and firewalls,
and policy for direct access versus relays.

## Production validation

Compare encrypted GameStream and the opt-in transport with matched Hermes and
Hestia builds, hardware, codec, resolution, frame rate, bitrate, and content.
Record the transport actually selected, the network path, and whether a change
fell back to GameStream.

| Scenario | Evidence to collect |
| --- | --- |
| Paired control on IPv4 and IPv6 | One authenticated read over WebTransport, cold and warm startup timings, refusal after permission revocation |
| Older Hermes, stock GameStream host, and blocked UDP | GameStream fallback, startup delay, and the resulting media protection |
| Direct, VPN, and relayed routes | Which route carried the stream, loaded delay, recovery, and transport overhead |
| Real Wi-Fi to mobile-data transition | Session continuity, time frozen, audio gaps, and time to recover |
| Keyframe bursts, sustained motion, burst loss, and reduced MTU | First picture, p95 input-to-present, frame delivery, queue delay, packet repair, and audio continuity |
| Chromium, Firefox, and Safari | Pairing, certificate rotation, successful media playback through WebCodecs, and fallback behavior |
| Android on battery | APK size, thread count, CPU and power during matched sustained streams |

These production scenarios remain pending. Use the
[transport research plan](RESEARCH.md) for the implementation order and
GameStream baseline procedure.
