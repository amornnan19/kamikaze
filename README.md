# kamikaze 神風

![kamikaze listing build and dependency folders across Rust, Next.js, NestJS, Laravel and Node.js projects, with stale ones marked recommend and one locked](assets/results.png)

A fast terminal tool that finds the build outputs and dependency folders
bloating your disk, and deletes the ones you pick. Think
[npkill](https://github.com/voidcosmos/npkill), but for more than Node, and
careful about what it lets you delete.

| Category | What it cleans |
|---|---|
| Rust | `target/` |
| Node.js | `node_modules/` |
| Next.js | `.next/`, `node_modules/` |
| NestJS | `dist/`, `node_modules/` |
| Laravel | `vendor/`, `node_modules/`, `storage/framework/views` |
| Python | `.venv/`, `venv/`, `.pytest_cache/`, `.mypy_cache/`, `.ruff_cache/`, `.tox/`, `.nox/` |
| Go | `vendor/` |
| Flutter | `build/`, `.dart_tool/` (`ios/Pods` and Android build dirs show under Apple and JVM) |
| JVM | `build/`, `.gradle/` (Gradle), `target/` (Maven) |
| Apple | `Pods/` (CocoaPods), `.build/` (SwiftPM) |
| .NET | `bin/`, `obj/` |

## Safe by default

Everything kamikaze lets you delete is something the next `cargo build`,
`npm install` or `composer install` puts back exactly. Anything else shows as
**(locked)** and cannot be marked:

- `node_modules/` or `vendor/` with no lockfile next to its `package.json` or
  `composer.json` (a monorepo's root lockfile counts), since a reinstall could
  pull different versions, or whose lockfile is older than the manifest
  (edited without reinstalling)
- a Rust `target/` with no `Cargo.toml`, which could not be rebuilt
- a NestJS `dist/` with no `src/` to rebuild it from
- a folder that changed in the last 10 minutes, which a dev server or build
  may be using
- a folder containing files tracked by git, by its own repo or by any repo
  around it
- a folder inside a git repo that git cannot read (for example a worktree
  whose main checkout was moved or pruned, or a stray `.git` in a parent
  folder), since kamikaze cannot prove nothing in it is tracked
- a folder with a git repo inside it (for example a package installed from
  source), whose local commits a reinstall would not bring back (SwiftPM's own
  checkouts in `.build` are re-cloned and do not count)

A folder only counts as a Rust build output when it is a `target/` next to a
`Cargo.toml`, or carries both markers cargo writes (`.rustc_info.json` and a
`CACHEDIR.TAG`).

Each check runs again right before deletion. Symlinks are never followed, and
folders untouched for 30 days or more are marked **(recommend)**.

## Install

Needs a Rust toolchain.

```bash
cargo install --git https://github.com/amornnan19/kamikaze --locked --root ~/.local
```

This puts `kamikaze` in `~/.local/bin`, which should be on your `PATH`.
From a clone, `make install` does the same.

To update later:

```bash
kamikaze --update     # installs the latest commit in place, if there is one
kamikaze --version
```

## Use

On the first run kamikaze asks which folder holds your projects, offering the
current folder and common places like `~/code` or `~/projects`, or one you type.
It remembers the choice. To change it later:

```bash
kamikaze --save ~/code ~/work # new default folders
kamikaze --where              # show the default folders
kamikaze --reset              # forget them, the next run asks again
```

or press `p` inside the TUI. A path given on the command line, or in
`KAMIKAZE_PATH` (colon separated), is used instead of the saved one.

```bash
kamikaze ~/code               # scan another folder just this once
kamikaze -c next,laravel      # skip the category picker
kamikaze --list --global      # text report, including ~/.cargo, ~/.npm and composer caches
```

Pick a category first, **All** is the default:

![Category picker with All, Rust, Node.js, Next.js, NestJS, Laravel, Python, Go, Flutter, JVM, Apple and .NET](assets/picker.png)

| Key | Action |
|---|---|
| `↑` `↓` / `j` `k` | move |
| `space` | mark a row, or every unlocked row on **Select all** |
| `r` | mark everything recommended |
| `a` | mark all or none |
| `d` | delete marked rows, after a `y` confirmation |
| `s` | rescan |
| `c` | back to the category picker |
| `p` | change the default folder |
| `q` / `Ctrl-C` | quit |

SIZE is the space a delete gives back: files hard-linked from outside the
folder (pnpm's store) count as 0.

## Develop

```bash
make run      # build and open the TUI
make test
make lint     # clippy and rustfmt
```

## License

[MIT](LICENSE)
