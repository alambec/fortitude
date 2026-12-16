# charls-sys, with CharLS 2.4.5

The crate [charls-sys](https://github.com/coradoya/charls-sys) `2.4.6+charls.2.4.5` as published on crates.io, with the
CharLS sources its version announces. The published crate contains those of CharLS 2.4.2, without the fixes of
[GHSA-mqrg-gfc8-73ff](https://github.com/team-charls/charls/security/advisories/GHSA-mqrg-gfc8-73ff) (2.4.4) and
[GHSA-vx55-856r-qqxw](https://github.com/team-charls/charls/security/advisories/GHSA-vx55-856r-qqxw) (2.4.5).

- `charls/`: `src`, `include`, `CMakeLists.txt` and `LICENSE.md` of the tag `2.4.5` of
  <https://github.com/team-charls/charls>, unmodified.
- Everything else but this file: the published crate, unmodified (`Cargo.toml` is its `Cargo.toml.orig`).

It replaces the published crate through `[patch.crates-io]` in the `Cargo.toml` of the workspace. Remove both once a
published version contains CharLS 2.4.5 or later: check `charls/include/charls/version.h`, not the version of the crate.
