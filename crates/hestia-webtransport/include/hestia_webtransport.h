#ifndef HESTIA_WEBTRANSPORT_H
#define HESTIA_WEBTRANSPORT_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct hestia_webtransport_handle hestia_webtransport_handle;

/* Return 1 to allow. A null peer with zero length is a certificate-only lookup
 * before proof of possession. Otherwise peer is the authenticated socket
 * address as UTF-8, including the port. Both inputs are valid only for this call.
 * The callback may run on the listener thread until stop returns. It must not
 * throw or call start/stop. */
typedef uint8_t (*hestia_webtransport_authorize)(
    const uint8_t *certificate_der, size_t certificate_len,
    const char *peer, size_t peer_len);

typedef struct {
    const char *bind_ip;
    uint16_t port;
    const uint8_t *certificate_pem;
    size_t certificate_len;
    const uint8_t *private_key_pem;
    size_t private_key_len;
    hestia_webtransport_authorize authorize;
} hestia_webtransport_options;

enum {
    HESTIA_WEBTRANSPORT_OK = 0,
    HESTIA_WEBTRANSPORT_INVALID_ARGUMENT = 1,
    HESTIA_WEBTRANSPORT_INVALID_IDENTITY = 2,
    HESTIA_WEBTRANSPORT_BIND_FAILED = 3,
    HESTIA_WEBTRANSPORT_THREAD_FAILED = 4,
};

/* Inputs must be live through start. The output slots must be writable and
 * disjoint from each other and the inputs. Outputs are written only on success.
 * Port zero lets the OS assign a port. */
uint32_t hestia_webtransport_start(const hestia_webtransport_options *options,
                                  hestia_webtransport_handle **handle,
                                  uint16_t *bound_port);

/* Consume a handle exactly once and wait for all callbacks to finish.
 * A null handle is accepted. */
void hestia_webtransport_stop(hestia_webtransport_handle *handle);

#ifdef __cplusplus
}
#endif

#endif
