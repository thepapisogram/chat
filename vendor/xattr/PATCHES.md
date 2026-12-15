# Patches

`xattr` 0.2.3 from crates.io, which GPUI pulls in through `zed-async-tar`.

- `src/sys/mod.rs`: on Linux and Android, `ENOATTR` is `libc::ENODATA`.
  libc 0.2.191 no longer defines `libc::ENOATTR` on Linux, so the published
  crate fails to build there.
