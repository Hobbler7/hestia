# Paired WebTransport control spike

This standalone tool exercises the first read-only control exchange proposed in
[Hestia #33](https://github.com/Open-Pantheon/hestia/issues/33). It uses HTTP/3
WebTransport over Quinn and rustls with the ring provider. The fixture uses the
reusable listener and status client in [hestia-webtransport](../../crates/hestia-webtransport/README.md).
It binds only to IPv4 or IPv6 loopback. The production applications do not
depend on this tool.

Run from the repository root:

~~~sh
cargo run --locked --manifest-path tools/webtransport-control-spike/Cargo.toml
RUSTFLAGS="--cfg=web_sys_unstable_apis" cargo check --locked --lib --target wasm32-unknown-unknown \
  --manifest-path tools/webtransport-control-spike/Cargo.toml
~~~

The first command creates temporary identities using Hestia's existing
certificate format. The native client uses the same pinned-host verifier as
GameStream. Quinn negotiates the connection using mutual TLS. The server checks
the authenticated peer against a fixture pairing registry on every status
request. The tool checks that the paired client receives a status response,
the wrong host pin and an unpaired certificate are rejected, the wrong
WebTransport path returns 404, and pairing changes take effect without a listener
restart. Changing route permissions and revoking the client also affect requests
on an existing session.

The second command checks that the bounded status exchange also compiles against
the browser WebTransport backend. It requires the Rust WASM standard library.
Browser pairing, certificate delivery and rotation, and an actual browser
connection remain integration tests. The wire bytes in the spike are a fixture
and may change before the protocol is published.

## Probe a paired Hermes host

Run the opt-in status probe with the Hestia data directory and the host ID from
`hestia list`. Use a Hermes build with the WebTransport adapter and set
`hestia_webtransport_port` to enable the UDP listener.

~~~sh
cargo run --locked --manifest-path tools/webtransport-control-spike/Cargo.toml \
  --bin paired-status -- "$HESTIA_DATA_DIR" HOST_ID
~~~

The probe uses the paired identity and pinned host certificate. After
authenticated HTTPS discovery, WebTransport gets a 50 ms head start.
The probe accepts the first successful status response and gives WebTransport
at most 750 ms. If the endpoint is missing, it checks GameStream immediately.
The probe only performs read-only status checks.

Use the lockfile. WebTransport Quinn 0.14.0 expects the rind-rustls 0.23.3
provider API used in its own lockfile. Resolving to 0.23.5 caused a compile
failure. This tool passes Quinn's rustls configuration to WebTransport.

The [QUIC media spike](../quic-media-spike/README.md) covers datagrams and
migration. The opt-in Hermes endpoint checks live pairing and advertises itself over
paired HTTPS. Playback, WAN performance, browser access, and Android resource
use still need validation.
