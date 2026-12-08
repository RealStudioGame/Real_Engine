/*
 * real_engine.h - the C ABI of engine.dll.
 *
 * This header is the contract between the engine DLL and any host that loads it.
 * Every function is `extern "C"`, takes and returns only integers, floats and
 * caller-owned buffers, and never transfers ownership of memory across the
 * boundary. A host written in C, C++, Rust or anything else with a C FFI can use
 * it without sharing an allocator or a language runtime with the engine.
 *
 * Versioning
 * ----------
 * An interface version is packed as `major << 16 | minor`. Compare the major
 * half before calling anything: a minor bump only adds functions, while a major
 * bump changes what existing calls mean. `engine_interface_version()` and
 * `engine_interface_major()` report it at runtime.
 *
 * Symbols
 * -------
 * Link against engine.dll's import library or resolve the names with
 * `GetProcAddress`. The names in this header are the exported names: they are
 * not decorated on x86-64, and `RE_CALL` is `__cdecl`.
 *
 * Strings
 * -------
 * No function here returns a pointer to engine memory. Text is written into a
 * buffer the host owns and NUL-terminated; the return value is the byte length
 * without the NUL. UTF-8 throughout. A too-small buffer receives a truncated,
 * still valid UTF-8 string, and a null buffer is always refused with 0.
 *
 * Example
 * -------
 *     HMODULE engine = LoadLibraryA("engine.dll");
 *     float tick = ((float (*)(void))GetProcAddress(engine, "engine_tickrate"))();
 */
#ifndef REAL_ENGINE_H
#define REAL_ENGINE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(_WIN32)
#  define RE_CALL __cdecl
#  if defined(REAL_ENGINE_BUILD)
#    define RE_API __declspec(dllexport)
#  else
#    define RE_API __declspec(dllimport)
#  endif
#else
#  define RE_CALL
#  define RE_API
#endif

/* Interface version of engine.dll that this header describes. */
#define RE_ENGINE_INTERFACE_MAJOR 1
#define RE_ENGINE_INTERFACE_MINOR 0

/* Pack a major and minor number the way every Real Engine DLL reports it. */
#define RE_INTERFACE_VERSION(major, minor) \
    ((((uint32_t)(major)) << 16) | ((uint32_t)(minor) & 0xffffu))

/* The major half of a packed interface version. */
#define RE_INTERFACE_MAJOR(version) ((uint32_t)(version) >> 16)

/* The minor half of a packed interface version. */
#define RE_INTERFACE_MINOR(version) ((uint32_t)(version) & 0xffffu)

/*
 * Packed interface version, for the loader's compatibility check.
 * Currently RE_INTERFACE_VERSION(1, 0).
 */
RE_API uint32_t RE_CALL engine_interface_version(void);

/* Major version alone, which is what a host should compare. */
RE_API uint32_t RE_CALL engine_interface_major(void);

/*
 * Simulation rate in ticks per second.
 *
 * This is the rate the server and client prediction both use. A host sizes its
 * fixed-step accumulator from it before it has loaded anything else.
 */
RE_API float RE_CALL engine_tickrate(void);

/* How many maps are installed. */
RE_API uint32_t RE_CALL engine_map_count(void);

/*
 * Copy the map name at `index` into `out` as UTF-8.
 *
 * Returns the byte length without the NUL, or 0 when `index` is past the end of
 * the list. See "Strings" above for the buffer contract.
 */
RE_API uint32_t RE_CALL engine_map_name(uint32_t index, char *out, uint32_t capacity);

/*
 * The sky colour for a given exposure and weather, written as four floats:
 * red, green, blue, alpha.
 *
 * `sun_yaw` and `sun_pitch` are in degrees, matching the angles an `env_sun`
 * entity is written with in a map. Returns 1 on success and 0 when `out` is
 * null. This is the same clear colour the renderer uses, so a menu backdrop can
 * match the first frame of the level.
 */
RE_API uint32_t RE_CALL engine_sky_colour(float exposure, float rain,
                                          float sun_yaw, float sun_pitch,
                                          float *out);

#ifdef __cplusplus
}
#endif

#endif /* REAL_ENGINE_H */
