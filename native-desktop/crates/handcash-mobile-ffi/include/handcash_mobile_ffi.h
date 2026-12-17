/* Copyright HandCash. Licensed under the Apache License, Version 2.0. */
/* C-ABI header for HandCashMobile.xcframework (iOS Swift staticlib) and native C hosts. */

#ifndef HANDCASH_MOBILE_FFI_H
#define HANDCASH_MOBILE_FFI_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct HcMobileHandle HcMobileHandle;

/**
 * Push-event callback invoked from Rust background threads (e.g. ViewProjector
 * coalesced patches). `event_json` is a valid UTF-8 NUL-terminated JSON string
 * borrowed only for the duration of the callback; copy if needed.
 */
typedef void (*hc_mobile_event_cb)(const char *event_json, void *user_data);

/**
 * Initialize the headless Rust mobile runtime.
 *
 * `config_json` must be a JSON object containing:
 *   {
 *     "userDataDir": "/abs/path",
 *     "durableDir": "/abs/path/durable",
 *     "brc39ArchiveDir": "/abs/path/brc39-archive",
 *     "testnet": false
 *   }
 * Returns an opaque handle on success, or NULL on failure (writing a heap-allocated
 * UTF-8 error string to `*out_err` if non-NULL; free with `hc_mobile_free_string`).
 */
HcMobileHandle *hc_mobile_init(
    const char *config_json,
    hc_mobile_event_cb event_cb,
    void *user_data,
    char **out_err
);

/**
 * Invoke a versioned JSON-RPC method on the runtime.
 * Returns a heap-allocated UTF-8 JSON envelope:
 *   {"ok":true,"result":...}  or  {"ok":false,"error":"..."}
 * Caller MUST free the returned pointer with `hc_mobile_free_string`.
 */
char *hc_mobile_invoke(
    HcMobileHandle *handle,
    const char *method,
    const char *params_json
);

/**
 * Deliver a host lifecycle event (`pause`, `resume`, `online`, `low_memory`).
 * `event_json` example: {"event":"resume","nowMs":1735000000000}
 * Returns a heap-allocated JSON envelope; free with `hc_mobile_free_string`.
 */
char *hc_mobile_lifecycle(
    HcMobileHandle *handle,
    const char *event_json
);

/**
 * Gracefully lock active account, stop background workers, and destroy the handle.
 * Safe to call with NULL.
 */
void hc_mobile_shutdown(HcMobileHandle *handle);

/**
 * Free any string allocated and returned by `hc_mobile_*`. Safe to call with NULL.
 */
void hc_mobile_free_string(char *ptr);

#ifdef __cplusplus
}
#endif

#endif /* HANDCASH_MOBILE_FFI_H */
