/*
 * real_engine_modules.h - the C ABIs of client.dll, server.dll, physics.dll and
 * render.dll.
 *
 * Each module is loaded by name at runtime, the way Source loads its game DLLs,
 * and answers a `*_interface_version` symbol before anything else is called.
 * The rules from real_engine.h apply here too: plain data only, caller-owned
 * buffers, NUL-terminated UTF-8, and a null buffer refused with 0.
 *
 * Handles
 * -------
 * `client_create*` and `server_create` return a small `uint32_t` handle, or 0
 * when no object could be made. Every other call takes that handle and returns
 * 0 or 1 (or a count) as documented. Handles are not pointers and are not
 * thread-affine; the modules serialise access to their tables internally.
 *
 * Geometry
 * --------
 * `*_set_world` takes a flat array of axis-aligned boxes, six floats per box:
 * `min.x, min.y, min.z, max.x, max.y, max.z`. Z is up, the world is left-handed,
 * and distances are in world units. A null pointer with a zero count clears the
 * world.
 */
#ifndef REAL_ENGINE_MODULES_H
#define REAL_ENGINE_MODULES_H

#include <stdint.h>
#include "real_engine.h"

#ifdef __cplusplus
extern "C" {
#endif

/* --------------------------------------------------------------------------
 * client.dll - connection, prediction and the menu
 * -------------------------------------------------------------------------- */

#define RE_CLIENT_INTERFACE_MAJOR 3
#define RE_CLIENT_INTERFACE_MINOR 0

/* Packed interface version, currently RE_INTERFACE_VERSION(3, 0). */
RE_API uint32_t RE_CALL client_interface_version(void);
RE_API uint32_t RE_CALL client_interface_major(void);

/* The tickrate the client predicts at; must match engine_tickrate(). */
RE_API float RE_CALL client_tickrate(void);

/*
 * Pack a server address into the form client_create expects.
 *
 * `address` is `host | (port << 8)`, where host is the first octet of
 * `127.0.0.1`. Prefer client_create_ipv4 for any other address.
 */
RE_API uint32_t RE_CALL client_make_address(uint8_t host, uint16_t port);

/* Create a client for a packed host/port address. Returns a handle or 0. */
RE_API uint32_t RE_CALL client_create(uint32_t address);

/*
 * Create a client for a full IPv4 address and port.
 *
 * `octets` is the address with the most significant octet first, so 127.0.0.1 is
 * 0x7f000001 and 192.168.1.5 is 0xc0a80105.
 */
RE_API uint32_t RE_CALL client_create_ipv4(uint32_t octets, uint16_t port);

/*
 * Same as client_create, with a display name the server's roster shows.
 * `name` points at `name_len` bytes of UTF-8 and may be null when `name_len` is
 * 0, which lets the server choose a name.
 */
RE_API uint32_t RE_CALL client_create_with_name(uint32_t address,
                                                const uint8_t *name,
                                                uint32_t name_len);

/* Destroy a client. Returns 1 on success and 0 for an unknown handle. */
RE_API uint32_t RE_CALL client_destroy(uint32_t handle);

/* Replace the client's collision world. See "Geometry" above. */
RE_API uint32_t RE_CALL client_set_world(uint32_t handle,
                                         const float *boxes,
                                         uint32_t count);

/* Open the connection to the server. Returns 1 on success. */
RE_API uint32_t RE_CALL client_connect(uint32_t handle);

/*
 * Advance prediction by `dt` seconds with a user command.
 *
 * `cmd` points at seven floats: buttons, forwardmove, sidemove, upmove, pitch,
 * yaw, roll. It may be null for an idle tick. `received` receives 1 when a
 * snapshot arrived during the tick and may be null. Returns 1 for a live handle.
 */
RE_API uint32_t RE_CALL client_tick(uint32_t handle, const float *cmd,
                                    float dt, uint32_t *received);

/* Copy the predicted origin (three floats) into `out`. Returns 1 on success. */
RE_API uint32_t RE_CALL client_origin(uint32_t handle, float *out);

/* Copy the predicted view angles (three floats) into `out`. Returns 1 on success. */
RE_API uint32_t RE_CALL client_angles(uint32_t handle, float *out);

/* Connection state: 0 offline, then the values the engine's Connection enum uses. */
RE_API uint32_t RE_CALL client_connection(uint32_t handle);

/* This client's player id. */
RE_API uint32_t RE_CALL client_player_id(uint32_t handle);

/* Copy another player's origin into `out`. Returns 1 when that slot is known. */
RE_API uint32_t RE_CALL client_player_origin(uint32_t handle, uint32_t slot,
                                             float *out);

/* Packets received so far, for a network diagnostic. */
RE_API uint32_t RE_CALL client_packets(uint32_t handle);

/* Close the connection, keeping the client object alive. Returns 1 on success. */
RE_API uint32_t RE_CALL client_disconnect(uint32_t handle);

/*
 * Map download state: 0 waiting, 1 downloading, 2 ready, 3 failed.
 *
 * In the failed state client_map_state_name carries the reason instead of a map
 * name, so a launcher can show it without a second call.
 */
RE_API uint32_t RE_CALL client_map_state(uint32_t handle);

/* Copy the map name (or failure reason) into `out` as UTF-8. */
RE_API uint32_t RE_CALL client_map_state_name(uint32_t handle, uint8_t *out,
                                              uint32_t capacity);

/* Download progress 0..100, or 0 when not downloading. */
RE_API uint32_t RE_CALL client_map_state_progress(uint32_t handle);

/* Copy another player's display name into `out` as UTF-8. */
RE_API uint32_t RE_CALL client_player_name(uint32_t handle, uint32_t slot,
                                           uint8_t *out, uint32_t capacity);

/*
 * The menu entry points follow the same handle pattern:
 *
 *   client_menu_create, client_menu_destroy, client_menu_is_open,
 *   client_menu_screen, client_menu_set_maps, client_menu_map_count,
 *   client_menu_map_name, client_menu_chosen_map, client_menu_choose_map,
 *   client_menu_back, client_menu_toggle, client_menu_open_pause,
 *   client_menu_open_main, client_menu_close, client_menu_key,
 *   client_menu_hint
 *
 * They are declared in crates/client/src/lib.rs. The two overlay-drawing calls,
 * client_menu_draw and client_menu_draw_hint, take a text batch whose layout is
 * part of the engine major version, so a host outside this repository should use
 * the engine's own overlay rather than building that struct by hand.
 */

/* --------------------------------------------------------------------------
 * server.dll - authoritative simulation
 * -------------------------------------------------------------------------- */

#define RE_SERVER_INTERFACE_MAJOR 1
#define RE_SERVER_INTERFACE_MINOR 1

RE_API uint32_t RE_CALL server_interface_version(void);
RE_API uint32_t RE_CALL server_interface_major(void);

/* The tickrate the server steps at. */
RE_API float RE_CALL server_tickrate(void);

/* The port a server binds when none is given. */
RE_API uint16_t RE_CALL server_default_port(void);

/*
 * Create a server for a packed host/port address.
 *
 * `dedicated` non-zero runs it without a local player. Returns a handle or 0
 * when the address cannot be bound.
 */
RE_API uint32_t RE_CALL server_create(uint32_t address, uint32_t dedicated);

/* Pack a host and port the way server_create expects. */
RE_API uint32_t RE_CALL server_make_address(uint8_t host, uint16_t port);

/*
 * Register the map the server is running.
 *
 * `name` is the map name and `data` the raw file bytes; the server copies both,
 * so the caller can free them after the call. Clients use the name and hash to
 * decide whether they need to download. Either pointer may be null with a zero
 * length. Returns 1 on success.
 */
RE_API uint32_t RE_CALL server_set_map(uint32_t handle,
                                       const uint8_t *name, uint32_t name_len,
                                       const uint8_t *data, uint32_t data_len);

/* Replace the server's collision world. See "Geometry" above. */
RE_API uint32_t RE_CALL server_set_world(uint32_t handle,
                                         const float *boxes,
                                         uint32_t count);

/* The port the server actually bound, as a packed address. */
RE_API uint32_t RE_CALL server_address(uint32_t handle);

/*
 * Run one authoritative tick of `dt` seconds.
 *
 * `clients` receives the connected client count and may be null. Returns the
 * number of commands the tick consumed, or 0 for an unknown handle.
 */
RE_API uint32_t RE_CALL server_step(uint32_t handle, float dt, uint32_t *clients);

/* Run `ticks` ticks paced at the server's tickrate. Returns the ticks run. */
RE_API uint32_t RE_CALL server_run(uint32_t handle, uint32_t ticks);

/* Number of connected clients. */
RE_API uint32_t RE_CALL server_client_count(uint32_t handle);

/* Copy a connected client's origin into `out`. Returns 1 when the slot is used. */
RE_API uint32_t RE_CALL server_client_origin(uint32_t handle, uint32_t slot,
                                             float *out);

/* 1 when the server was created dedicated. */
RE_API uint32_t RE_CALL server_is_dedicated(uint32_t handle);

/* --------------------------------------------------------------------------
 * physics.dll - Jolt Physics backend
 * -------------------------------------------------------------------------- */

#define RE_PHYSICS_INTERFACE_MAJOR 1
#define RE_PHYSICS_INTERFACE_MINOR 0

RE_API uint32_t RE_CALL physics_interface_version(void);
RE_API uint32_t RE_CALL physics_interface_major(void);

/* Jolt's own version, packed the same way. Currently 5.6. */
RE_API uint32_t RE_CALL physics_jolt_version(void);

/* Copy the backend name, for example "Jolt Physics 5.6.0", into `out`. */
RE_API uint32_t RE_CALL physics_backend_name(uint8_t *out, uint32_t capacity);

/* Copy the reason the last self test failed into `out`; empty after success. */
RE_API uint32_t RE_CALL physics_last_error(uint8_t *out, uint32_t capacity);

/*
 * Box centre height from the last successful self test.
 *
 * NaN before any run. The self test drops a unit box onto a floor at y = 0, so a
 * healthy backend reports about 0.5.
 */
RE_API float RE_CALL physics_last_resting_height(void);

/*
 * Create a Jolt world, drop a box on a floor and step it for five seconds.
 *
 * Returns 0 on success. Negative codes name the stage that failed: -1 world,
 * -2 shape, -3 body, -4 step, -5 read-back, -6 the box did not settle on the
 * floor. physics_last_error carries the readable reason.
 */
RE_API int32_t RE_CALL physics_self_test(void);

/* --------------------------------------------------------------------------
 * render.dll - Direct3D 11 backend
 * -------------------------------------------------------------------------- */

#define RE_RENDER_INTERFACE_MAJOR 1
#define RE_RENDER_INTERFACE_MINOR 0

RE_API uint32_t RE_CALL render_interface_version(void);
RE_API uint32_t RE_CALL render_interface_major(void);

/* Copy the backend name, currently "Direct3D 11", into `out`. */
RE_API uint32_t RE_CALL render_backend_name(uint8_t *out, uint32_t capacity);

/* Copy the adapter description from the last self test into `out`. */
RE_API uint32_t RE_CALL render_adapter_name(uint8_t *out, uint32_t capacity);

/* Copy the reason the last self test failed into `out`; empty after success. */
RE_API uint32_t RE_CALL render_last_error(uint8_t *out, uint32_t capacity);

/*
 * D3D feature level the last device reached, as the raw D3D_FEATURE_LEVEL.
 * 0xb000 is 11.0, 0xa000 is 10.0. Zero before any successful run.
 */
RE_API uint32_t RE_CALL render_feature_level(void);

/* 1 when hardware device creation failed and WARP answered instead. */
RE_API uint32_t RE_CALL render_uses_warp(void);

/*
 * Create a Direct3D 11 device without a window.
 *
 * Tries hardware first, then WARP. Returns 0 on success and -1 when no device
 * could be created at all; render_last_error says why.
 */
RE_API int32_t RE_CALL render_self_test(void);

#ifdef __cplusplus
}
#endif

#endif /* REAL_ENGINE_MODULES_H */
