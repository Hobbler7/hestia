# Hestia WebTransport control

This crate contains the shared, bounded read-only status exchange and native
endpoints for [Hestia #33](https://github.com/Open-Pantheon/hestia/issues/33).
The native client uses the existing GameStream host pin and client identity
over Quinn and rustls. The status exchange also builds against the browser
WebTransport backend.

The native listener takes the host certificate and key at bind time and checks
the current pairing registry through a host-supplied callback. A certificate
lookup during TLS admission supplies the trust decision. Rustls still validates
the certificate and handshake. Once a peer is authenticated, the listener
checks the peer certificate and current socket address before dispatching each
status request. The caller supplies the runtime and shutdown signal. The
listener bounds concurrent sessions, negotiation time, and message size.

The [control spike](../../tools/webtransport-control-spike/README.md) is the
standalone native and browser build harness. The main Hestia Cargo workspace
does not pull this crate into the application build yet. Keep the spike's
compatible dependency versions when integrating the crate with a host or app.

The first Hermes consumer still needs an operator opt-in, the live registry and
route lookup, and paired HTTPS capability advertisement after a successful
bind. It also needs a paired client run and fallback validation. The current
binary protocol is a read-only status fixture.

## Hermes C ABI

A native static library with the optional hestia-webtransport feature
hermes-abi exports the functions in [hestia_webtransport.h](include/hestia_webtransport.h).
The caller supplies PEM buffers, an IP and port, and a synchronous current
pairing lookup. Start reports the bound port after the worker binds the socket.
Stop consumes the handle and joins the worker, so the caller can release
its registry after stop returns. The listener limits the graceful UDP drain.

Run the ABI integration test from the repository root.

~~~sh
cargo test --locked --manifest-path tools/webtransport-control-spike/Cargo.toml --test abi
~~~

The test covers an occupied port, the authenticated status request and live
origin policy, shutdown, and rebinding the UDP port. Hermes still needs to
call the ABI from its host lifecycle and advertise only the bound endpoint.
