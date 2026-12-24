# C format plugin template

A complete importer + exporter for the toy `.bonelist` text format in one
C99 file, `bonelist_plugin.c`, written against the public header
`crates/plugin-abi/include/bonewrite_plugin.h`. It declares ABI v1
(`RIG_API_V1`), which the host still loads; the host then reports every
image, texture and animation clip the exporter cannot write. To read or
write those, declare `RIG_API_V2` in both `RigPluginInfo` and
`plugin.toml` (`api_version = "2"`), use the v2 `RigHost` functions, and
report what you drop yourself (ADR-0049). The Rust template in
`../rust-format-plugin` implements the same format.

## Build

The library must be named after the manifest's `library` key
(`bonelist_c`) and placed in `bin/<platform>/` next to `plugin.toml`.
Platform directories are `<os>-<arch>` (`windows-x86_64`, `linux-x86_64`,
`linux-aarch64`), and `macos-universal` on macOS.

MSVC (Developer Command Prompt, x64):

```bat
mkdir bin\windows-x86_64
cl /nologo /std:c11 /W4 /WX /O2 /LD /I <bonewrite>\crates\plugin-abi\include ^
   bonelist_plugin.c /Fe:bin\windows-x86_64\bonelist_c.dll
```

MSVC has no `/std:c99` switch; the file is C99 and also compiles as C11.
`RIG_EXPORT` expands to `__declspec(dllexport)`, so no `.def` file is
needed.

gcc / clang (Linux):

```sh
mkdir -p bin/linux-x86_64
cc -std=c99 -Wall -Wextra -Werror -O2 -shared -fPIC -fvisibility=hidden \
   -I <bonewrite>/crates/plugin-abi/include \
   bonelist_plugin.c -o bin/linux-x86_64/libbonelist_c.so -lm
```

macOS: same as Linux but `-dynamiclib` (add `-arch x86_64 -arch arm64` for
a universal binary), output `bin/macos-universal/libbonelist_c.dylib`.

## Rules the template follows

- File I/O only through `RigHost.read_file` / `write_file`. Without the
  user's approval of `read_files` / `write_files` these calls fail with
  `RIG_ERR_PERMISSION`.
- `read_file` memory is released with `RigHost.free`.
- Pointers from host read functions (`name` fields and the like) are valid
  only during the current call, so copy anything you keep.
- Syntax errors are reported with `scene_report(..., RIG_CAT_ERROR, ...)`,
  and the call returns `RIG_ERR_FORMAT`.
- `validate()` reports everything the format cannot hold as
  `RIG_CAT_DROPPED`. The conformance suite fails a round trip that loses
  data no report entry accounts for.
- C has no exceptions, but never `abort()`/`exit()`: a crash takes the
  host down with it. Use the out-of-process worker tier for untrusted code.

## Check it

Run the plugin conformance suite (`bw_conformance::run`, see
`PLUGIN_GUIDE.md`) on the package directory. The repository test
`crates/conformance/tests/templates.rs` compiles this file with MSVC when
MSVC is installed, then runs the suite on it.
