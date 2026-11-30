# kamikaze 神風

![kamikaze listing build and dependency folders across Rust, Node.js, Next.js, NestJS, Laravel, Python, Go, Flutter, JVM, Apple and .NET projects, with stale ones marked recommend and one locked](assets/results.png)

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
| Python | `.venv/`, `venv/`, `.pytest_cache/`, `.mypy_cache/`, `.ruff_cache/`, `.tox/`, `.nox/`, `__pycache__/` (one row per project) |
| Go | `vendor/` |
| Flutter | `build/`, `.dart_tool/` (`ios/Pods` and Android build dirs show under Apple and JVM) |
| JVM | `build/`, `.gradle/` (Gradle), `target/` (Maven) |
| Apple | `Pods/` (CocoaPods), `.build/` (SwiftPM) |
| .NET | `bin/`, `obj/` |

## Safe by default

Everything kamikaze lets you delete is something the next build, install or
restore puts back exactly. Anything else shows as
**(locked)** and cannot be marked:

- `node_modules/` or `vendor/` with no lockfile next to its `package.json` or
  `composer.json` (a monorepo's root lockfile counts), since a reinstall could
  pull different versions
- `node_modules/` or `vendor/` whose lockfile is older than its manifest and no
  longer records the same dependency ranges (npm and pnpm lockfiles are read;
  others, `composer.lock` included, go by age)
- `node_modules/` whose lockfile is older than another file that decides the
  install: `.npmrc` (unless it only holds credentials, registries, proxies or
  TLS settings), and for pnpm `pnpm-workspace.yaml` (here or in a parent
  workspace), `.pnpmfile.cjs`/`.mjs` or a custom pnpmfile, patch files (the
  `patches/` dir counts once something is patched), and the workspace root
  `package.json` when its dependency ranges changed. With pnpm, an edit to
  `pnpm-workspace.yaml` or `.npmrc` counts as handled once that folder's own
  `node_modules/.modules.yaml` is newer than it, unless an `.npmrc` sets
  `lockfile`; a `pnpm-workspace.yaml` edit is cleared by an install only while
  its catalogs and overrides match what the lockfile recorded. Pnpmfiles,
  patch files, the root `package.json` and any `.npmrc` with an npm lockfile
  always need a newer lockfile, because an install that applies them rewrites
  it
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
- a folder with a part kamikaze cannot read, since a git repo could hide there
- a Python `.venv/` or `venv/` with no lockfile (`uv.lock`, `poetry.lock`,
  `Pipfile.lock` or `pdm.lock`) or one older than its manifest; a hand-written
  `requirements.txt` does not count, as it leaves transitive versions free
- a Python `__pycache__` that holds anything besides `.pyc` or `.pyo` files
- a Go `vendor/` with no `go.sum`, or one older than `go.mod`
- a Flutter `build/` or `.dart_tool/` with no `pubspec.lock`, or one older
  than `pubspec.yaml`
- CocoaPods `Pods/` with no `Podfile.lock`, or one older than the `Podfile`
- SwiftPM `.build/` with no `Package.resolved`, or one older than
  `Package.swift`
- .NET `obj/` with no `packages.lock.json` (or `Directory.Packages.props`
  above it), or with a lockfile older than the project file
- .NET `bin/`, always: apps run from it write data there (a SQLite file,
  logs) that a build does not recreate
- a Gradle `build/` or `.gradle/` with no Gradle build file, or a Maven
  `target/` with no `pom.xml`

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
kamikaze --list --global      # text report, including global caches (cargo, npm, composer, Go, Gradle, Maven, NuGet, Xcode)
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
folder (such as pnpm's store on Linux) count as 0. On macOS pnpm clones files
instead, so they count in full.

## Develop

```bash
make run      # build and open the TUI
make test
make lint     # clippy and rustfmt
python3 -m http.server -d site 8080   # preview the landing page
```

## License

[MIT](LICENSE)
