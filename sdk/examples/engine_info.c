/*
 * engine_info.c - load engine.dll, physics.dll and render.dll and print what
 * they report.
 *
 * This is the smallest useful SDK example: it demonstrates the load, version
 * check and buffer contract every host starts with. It resolves symbols with
 * GetProcAddress so it needs no import libraries; the headers are included to
 * keep the signatures honest and to give the compiler the version macros.
 *
 * Build with MSVC:
 *
 *     cl /I..\include engine_info.c /Fe:engine_info.exe
 *
 * Run it from the folder that holds engine.dll (normally the game root). The
 * example also looks in bin/, where the launcher keeps physics.dll and
 * render.dll:
 *
 *     engine_info.exe
 */

#include <windows.h>
#include <stdio.h>
#include <stdint.h>

#include "real_engine.h"
#include "real_engine_modules.h"

typedef uint32_t(__cdecl *version_fn)(void);
typedef uint32_t(__cdecl *read_text_fn)(uint8_t *out, uint32_t capacity);
typedef int32_t(__cdecl *self_test_fn)(void);

static void *required(HMODULE module, const char *name) {
    void *symbol = (void *)GetProcAddress(module, name);
    if (symbol == NULL) {
        fprintf(stderr, "missing symbol %s\n", name);
    }
    return symbol;
}

/*
 * Load a module the way the launcher does: beside the executable first, then
 * in bin/, where the engine keeps the backend DLLs. Running the example from
 * the game root therefore finds engine.dll in the root and physics.dll in bin/.
 */
static HMODULE load_module(const char *name) {
    HMODULE module = LoadLibraryA(name);
    if (module != NULL) {
        return module;
    }
    char path[512];
    int written = snprintf(path, (size_t)sizeof(path), "bin\\%s", name);
    if (written > 0 && (size_t)written < sizeof(path)) {
        module = LoadLibraryA(path);
    }
    return module;
}

/* Print a version as major.minor, the way every module packs it. */
static void print_version(const char *file, HMODULE module, const char *symbol) {
    version_fn read = (version_fn)required(module, symbol);
    if (read == NULL) {
        return;
    }
    uint32_t version = read();
    printf("%s: interface %u.%u\n", file, RE_INTERFACE_MAJOR(version),
           RE_INTERFACE_MINOR(version));
}

/* Read a string export into a stack buffer and print it. */
static void print_text(const char *label, HMODULE module, const char *symbol) {
    read_text_fn read = (read_text_fn)required(module, symbol);
    if (read == NULL) {
        return;
    }
    char buffer[256];
    uint32_t length = read((uint8_t *)buffer, (uint32_t)sizeof(buffer));
    if (length >= sizeof(buffer)) {
        length = (uint32_t)sizeof(buffer) - 1;
    }
    buffer[length] = '\0';
    printf("%s: %s\n", label, buffer);
}

int main(void) {
    HMODULE engine = load_module("engine.dll");
    if (engine == NULL) {
        fprintf(stderr, "could not load engine.dll (error %lu)\n", GetLastError());
        return 1;
    }

    print_version("engine.dll", engine, "engine_interface_version");

    /* Compare the major half before calling anything else. */
    version_fn engine_major = (version_fn)required(engine, "engine_interface_major");
    if (engine_major == NULL || engine_major() != RE_ENGINE_INTERFACE_MAJOR) {
        fprintf(stderr, "engine.dll is not interface %u\n", RE_ENGINE_INTERFACE_MAJOR);
        FreeLibrary(engine);
        return 1;
    }

    /* Read the tickrate and the map list through the same loader path. */
    float(__cdecl *tickrate)(void) = (float(__cdecl *)(void))required(engine, "engine_tickrate");
    uint32_t(__cdecl *map_count)(void) = (uint32_t(__cdecl *)(void))required(engine, "engine_map_count");
    if (tickrate != NULL && map_count != NULL) {
        uint32_t count = map_count();
        printf("tickrate: %.1f Hz, maps: %u\n", tickrate(), count);
    }

    /* The physics and render modules are optional; report what they can do. */
    HMODULE physics = load_module("physics.dll");
    if (physics != NULL) {
        print_version("physics.dll", physics, "physics_interface_version");
        print_text("physics backend", physics, "physics_backend_name");
        self_test_fn test = (self_test_fn)required(physics, "physics_self_test");
        if (test != NULL) {
            int32_t code = test();
            printf("physics self test: %s\n", code == 0 ? "ok" : "failed");
            if (code != 0) {
                print_text("physics error", physics, "physics_last_error");
            }
        }
        FreeLibrary(physics);
    }

    HMODULE render = load_module("render.dll");
    if (render != NULL) {
        print_version("render.dll", render, "render_interface_version");
        print_text("render backend", render, "render_backend_name");
        self_test_fn test = (self_test_fn)required(render, "render_self_test");
        if (test != NULL && test() == 0) {
            print_text("render adapter", render, "render_adapter_name");
        }
        FreeLibrary(render);
    }

    FreeLibrary(engine);
    return 0;
}
