# The command yyang

`yyang` checks YANG modules with the compiler of ydb-rs and shows them as a tree. Its
users check modules of other organizations (for example the BBF modules in
`docs/yang/bbf/`): they want to know if ydb-rs can use each module, and how the
modules look.

The owner chose the form on 2026-12-17: one command with subcommands, as `ypeer`.

## Approaches

| Approach | Advantage | Disadvantage |
|---|---|---|
| **Subcommands** (`yyang check`, `yyang tree`), chosen | The same form as `ypeer`. The name tells the function. More subcommands can come. | Users of pyang know `-f tree`. |
| Options as in pyang (`yyang -f tree`) | Users of pyang know them. | The same options with other meanings confuse. A check of each file of a directory has no place in that form. |
| New options of `ydb` | No new command. | The data tool and the module tool mix. |

## Usage

```text
yyang check PATH... [-p DIR]... [-v]
yyang tree FILE... [-p DIR]... [--features MODULE:F1,F2]...
```

- **Search path**: each directory in PATH, the directory of each file, and each `-p DIR`.
- **`check`**: a PATH that is a directory gives its `.yang` files (not its
  subdirectories). `check` loads each file alone, in a new `SchemaSet` that is lenient, so
  that it finds each problem and not only the first one. It prints one line for each file:
  `ok FILE`, `warn FILE: N warning(s)` or `FAIL FILE: ERROR`. With `-v`, each warning
  follows its file, with its module, line and message. The last lines give the totals and
  the number of each kind of warning, with its class.
- **`tree`**: loads all FILEs into one lenient `SchemaSet` and prints `SchemaSet::tree()`.
  The warnings go to stderr. `--features MODULE:F1,F2` switches on only those features of
  the module. `MODULE:` switches off all its features.

## Exit codes

| Code | When |
|---|---|
| 0 | Each module loads, and no warning is of class `Unresolved` or `Conformance`. |
| 1 | A module does not load, or a warning is of class `Unresolved` or `Conformance`. A strict load in `ydb` and `yhub` fails for these classes. |
| 2 | The command line is wrong. |

A module with warnings of class `NotEnforced` or `Unsupported` only gives 0, because
`ydb` and `yhub` load it.

## Other changes

- `yyang` replaces the examples `yangcheck` and `yangtree`. They are removed.
- `make install` and `make uninstall` include `yyang`.
- The guide `docs/guides/commands.md` and `README.md` use `yyang`.
- Tests: `ydb/tests/yyang.rs` runs the command, as a user does.

## Remaining work

- No output formats other than the tree (pyang has YIN, JSON trees, UML and others).
- No recursive check of subdirectories.
- No check of data against the modules. `ydb -y ... -V` does that.
- `tree` does not show the YANG data structures (see "Remaining work" of
  `yang-datastore-design.md`).
