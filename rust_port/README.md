# Rust port

This crate is a side-by-side Rust rewrite of the ETS2/ATS Toolset. The proven
Python EXEs in `dist/` stay untouched until the parity suite passes.

## Toolchain

Installed locally with winget at `C:\Users\Administrator\.cargo\bin`:

```text
cargo 1.100.0
rustc 1.100.0
```

## Commands

```powershell
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
cargo test --manifest-path rust_port\Cargo.toml
cargo build --release --manifest-path rust_port\Cargo.toml
```

The release binary is `rust_port\target\release\ETS2_Toolset_Rust.exe`. It keeps
its own `rust_port\app_settings.json` and never rewrites the Python app's
`src\app_settings.json`.

## Packaged copies

The verification script also mirrors the Python `dist` layout:

- `dist\ETS2_Toolset_Rust\ETS2_Toolset_Rust.exe` + its own `app_settings.json`
- `dist\ETS2_Toolset_Rust_Single.exe` + `dist\app_settings_rust.json`

Both are copied from the latest release build on every verification run.

## Reference UI skin

The outer shell mirrors the installed `ETS-ATS Mod Manager`: 260px sidebar,
flexible workspace, 436px context panel and a 60px footer. The Golos Text and
Unbounded font subsets and the four manager images are embedded, so the EXE does
not need system fonts or external assets. All existing save/mod/plugin actions
remain behind the new layout; build presets, JSON export/import, screenshot
gallery and radio stations are persisted in `app_settings_rust.json`.

## Full verification

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File rust_port\tests\run_all_checks.ps1
```

This runs 15 checks: Python compile, 137 Python unit tests, Python GUI smoke,
real ATS save load with the proven Python decoder, fixture regeneration, 200 Rust
unit tests + 1 catalog probe + 7 parity tests, a real-save Rust decode, release
build, dist copy sync, three Rust EXE smokes, a Python-settings isolation guard,
and both shipped Python EXE smoke tests. All must print `ALL_CHECKS_OK`.

## Parity guard

`tests/gen_fixtures.py` runs the **Python** implementation and writes
`tests/data/python_fixtures.json`. `tests/parity.rs` then requires the Rust code
to produce exactly the same results for:

- 68 features and their metadata/edited text
- 20 theme palettes
- 58 preferences
- money parsing and SII money edits
- XP/level conversion

Regenerate fixtures after any intentional Python behaviour change:

```powershell
python rust_port\tests\gen_fixtures.py
cargo test --manifest-path rust_port\Cargo.toml --test parity
```
