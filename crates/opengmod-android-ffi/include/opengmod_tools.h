#ifndef OPENGMOD_TOOLS_H
#define OPENGMOD_TOOLS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/**
 * ABI contract version for binary compatibility checks.
 * Bump only on breaking changes to function signatures or callback layout.
 */
#define OGM_ABI_VERSION 1

/**
 * Log severity levels forwarded to ogm_platform_callbacks_t.log_callback.
 */
#define OGM_LOG_TRACE 0
#define OGM_LOG_DEBUG 1
#define OGM_LOG_INFO  2
#define OGM_LOG_WARN  3
#define OGM_LOG_ERROR 4

/**
 * Opaque runtime context handle.
 * Thread-safe for concurrent ogm_call_json calls; do not call ogm_free while
 * another thread is still executing inside ogm_call_json or ogm_set_callbacks.
 */
typedef struct ogm_handle ogm_handle_t;

/**
 * Platform callback table provided by the host (e.g., Android Kotlin layer).
 *
 * Every function pointer is optional (may be NULL). When a callback is NULL,
 * the corresponding host action is reported as unavailable rather than faked.
 * All callbacks must be safe to invoke from worker threads if the host
 * dispatches ogm_call_json concurrently.
 */
typedef struct ogm_platform_callbacks {
    /** Opaque host pointer forwarded as the first argument to every callback. */
    void* user_data;

    /**
     * Open an external URL in the system browser (e.g., Steam login / QR help).
     * Returns 0 on success, non-zero on failure.
     */
    int32_t (*open_browser)(void* user_data, const char* url);

    /**
     * Store opaque secret bytes (e.g., Steam refresh token) in host secure
     * storage (Android Keystore). Never pass plaintext passwords here.
     * Returns 0 on success, non-zero on failure.
     */
    int32_t (*store_secret)(
        void* user_data,
        const char* key,
        const uint8_t* data,
        size_t len
    );

    /**
     * Load opaque secret bytes previously stored under `key`.
     * On success, set *out_data and *out_len and return 0.
     * If `free_secret_buffer` is non-NULL, Rust releases *out_data with it
     * immediately after copying the bytes into Rust-owned memory.
     * Returns non-zero if not found or on error.
     */
    int32_t (*load_secret)(
        void* user_data,
        const char* key,
        uint8_t** out_data,
        size_t* out_len
    );

    /**
     * Optional destructor paired with `load_secret` for host-allocated buffers.
     */
    void (*free_secret_buffer)(void* user_data, uint8_t* data, size_t len);

    /**
     * Delete secret bytes stored under `key`.
     * Returns 0 on success (including if already absent), non-zero on failure.
     */
    int32_t (*delete_secret)(void* user_data, const char* key);

    /**
     * Move a file or directory to trash / recycle storage where supported.
     * Returns 0 on success, non-zero if unsupported or failed.
     */
    int32_t (*move_to_trash)(void* user_data, const char* path);

    /**
     * Forward structured log lines to host logging (e.g., Android logcat).
     * `level` is one of OGM_LOG_*. `tag` and `message` are UTF-8 C strings.
     */
    void (*log_callback)(
        void* user_data,
        int32_t level,
        const char* tag,
        const char* message
    );
} ogm_platform_callbacks_t;

/**
 * Create a new runtime context handle.
 *
 * `config_json` may be NULL or empty ("") to use default settings. If provided
 * and non-empty, it must be valid UTF-8 JSON object (e.g.,
 * {"game_root":"/sdcard/srceng","default_branch":"dev"}).
 *
 * Returns NULL if `config_json` is invalid UTF-8, invalid JSON, or not a JSON
 * object. Caller owns the returned handle and must release it with ogm_free.
 */
ogm_handle_t* ogm_init(const char* config_json);

/**
 * Create a new runtime context handle with initial host platform callbacks.
 *
 * The callback struct is copied by value into the handle; `user_data` must
 * remain valid until replaced via ogm_set_callbacks or destroyed via ogm_free.
 * Returns NULL under the same error conditions as ogm_init.
 */
ogm_handle_t* ogm_init_with_callbacks(
    const char* config_json,
    const ogm_platform_callbacks_t* callbacks
);

/**
 * Replace or clear (if `callbacks` is NULL) the platform callback table on an
 * existing handle. Passing a NULL `handle` is a safe no-op.
 */
void ogm_set_callbacks(
    ogm_handle_t* handle,
    const ogm_platform_callbacks_t* callbacks
);

/**
 * Destroy a handle created by ogm_init or ogm_init_with_callbacks.
 * Passing NULL is a safe no-op.
 */
void ogm_free(ogm_handle_t* handle);

/**
 * Invoke a JSON-RPC method on the handle.
 *
 * `method` must be a NUL-terminated UTF-8 method name (e.g., "version", "ping",
 * "capabilities.get", "game.build_launch_args", "workshop.parse_input",
 * "steam.status").
 * `params_json` may be NULL or empty (treated as "{}").
 *
 * Always returns a heap-allocated NUL-terminated UTF-8 JSON string containing
 * one of the two uniform envelopes:
 *   Success: {"ok":true,"data":...}
 *   Error:   {"ok":false,"error":{"code":"...","message":"..."}}
 *
 * Caller MUST free the returned pointer with ogm_string_free.
 */
char* ogm_call_json(
    ogm_handle_t* handle,
    const char* method,
    const char* params_json
);

/**
 * Free a string returned by ogm_call_json.
 * Passing NULL is a safe no-op. Do NOT pass the pointer from ogm_version.
 */
void ogm_string_free(char* ptr);

/**
 * Return the static NUL-terminated UTF-8 crate version string (e.g., "0.1.0").
 * The returned pointer has static lifetime and must NOT be freed.
 */
const char* ogm_version(void);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* OPENGMOD_TOOLS_H */
