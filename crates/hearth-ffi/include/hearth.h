// Hearth's engine and client state for the iOS app. Every call takes and
// returns JSON (see crates/hearth-ffi/src/ops.rs for the calls and
// src/views.rs for what reads return).
#ifndef HEARTH_H
#define HEARTH_H

#ifdef __cplusplus
extern "C" {
#endif

typedef struct HearthHandle HearthHandle;

// Called from any thread when there is something new to read. Must be thread-safe
// and must not call back into Hearth synchronously.
typedef void (*hearth_changed_fn)(void *ctx);

// Open Hearth. `options` is JSON: {"configDir", "dataDir", "mock", ...}.
// On failure returns NULL and sets *error (free it with hearth_free).
HearthHandle *hearth_open(const char *options, void *ctx, hearth_changed_fn changed, char **error);

// Run one call, e.g. {"op":"snapshot"}. Returns JSON; free it with hearth_free.
char *hearth_call(const HearthHandle *handle, const char *request);

void hearth_free(char *s);

// Stop the engine and free the handle.
void hearth_close(HearthHandle *handle);

#ifdef __cplusplus
}
#endif

#endif
