# Real Engine SDK

Headers and examples for writing a host that loads Real Engine's DLLs, or a
module that plugs into them.

The engine is split the same way Source is: a small executable owns the window
and the frame loop, the engine lives in `engine.dll`, and the parts that change
between games are separate DLLs loaded by name at runtime. Nothing in this
folder links the Rust engine statically. Everything crosses a C ABI made of
integers, floats and caller-owned byte buffers.

```
sdk/
  include/
    real_engine.h           engine.dll
    real_engine_modules.h   client.dll, server.dll, physics.dll, render.dll
  examples/
    engine_info.c           load every DLL and print what it reports
```

The build copies this folder to `dist/real_engine/sdk`, so it ships beside the
game content.

## What is loaded

| file             | lives in              | role                                     |
|------------------|-----------------------|------------------------------------------|
| `engine.dll`     | game root and `bin/`  | engine ABI, map list, sky colour          |
| `client.dll`     | `real_engine/bin/`    | prediction, snapshots, connection, menu   |
| `server.dll`     | `real_engine/bin/`    | authoritative simulation                  |
| `physics.dll`    | `bin/`                | Jolt Physics backend                      |
| `render.dll`     | `bin/`                | Direct3D 11 backend                       |
| `std-*.dll`      | beside `engine.dll`   | Rust runtime the engine DLL imports       |

`engine.dll` is a Rust `dylib`, so it needs the matching `std-*.dll` beside it.
The launcher, modules and tools all import it; keep the pair together.

The launcher searches, in order: its own directory, its `bin/`, every game root
from `gameinfo.txt` or `-game`, each root's `bin/`, and the working directory.
That is why the game DLLs belong in the mod's `bin/` and the engine's tools in
the engine's `bin/`.

## Loading a module

Every module exports a version symbol before anything else. Check the major half
first, then resolve the calls you need:

```c
HMODULE physics = LoadLibraryA("physics.dll");
uint32_t (*version)(void) =
    (uint32_t (*)(void))GetProcAddress(physics, "physics_interface_version");
uint32_t packed = version();

if (RE_INTERFACE_MAJOR(packed) != RE_PHYSICS_INTERFACE_MAJOR) {
    /* wrong module, do not call anything else */
}
```

A missing module is not fatal for the optional subsystems: the engine keeps its
own collision solver and renderer if `physics.dll` or `render.dll` is absent.
`client.dll` and `server.dll` are only needed for network play.

## The ABI rules

1. **Version first.** An interface version is `major << 16 | minor`. A minor
   bump only adds functions; a major bump changes the meaning of existing ones.
2. **Plain data only.** No Rust type, `String`, `Vec` or `Arc` crosses the
   boundary. Text is written into a buffer the caller owns and NUL-terminated;
   the return value is the byte length without the NUL.
3. **No shared ownership.** The module never hands out memory for the host to
   free, and never takes ownership of host memory beyond the call.
4. **Null is refused, not dereferenced.** A null output buffer returns 0.
5. **Handles are integers.** `client_create` and `server_create` return a small
   `uint32_t`, or 0 when they cannot make an object.

## Building the example

From `dist/real_engine/sdk/examples`, with the game root two levels up:

```bat
cl /I..\include engine_info.c /Fe:engine_info.exe
copy engine_info.exe ..\..\..\
cd ..\..\..
engine_info.exe
```

Expected output on a healthy install:

```
engine.dll: interface 1.0
tickrate: 66.0 Hz, maps: 18
physics.dll: interface 1.0
physics backend: Jolt Physics 5.6.0
physics self test: ok
render.dll: interface 1.0
render backend: Direct3D 11
render adapter: <your GPU>
```

The map count depends on how many maps are installed. The example searches the
current directory, then `bin/`, for each DLL, which is also what the launcher
does.

## Writing your own module

A module is a DLL that exports an `*_interface_version` function and whatever
else its interface names. Build it against the same engine headers as the
shipped modules, keep every exported signature `extern "C"`, and place the file
where the launcher searches. The launcher reports a wrong major rather than
calling into it, so a stale module fails with a message instead of corrupting
memory.

The Rust modules in this repository (`crates/client`, `crates/server`,
`crates/physics`, `crates/render`) are complete worked examples: each is a
`cdylib` with its own workspace root, built by `build.ps1` and copied into the
install tree.
