# Changes for RustRipper

This is version 0.1.2 of [texture2ddecoder](https://github.com/UniversalGameExtraction/texture2ddecoder) without its tests. These lines were changed:

- `src/bcn/bc3.rs`, `src/etc/eac.rs`, `src/etc/etc2.rs`: the 48 bits with the indices of a block are in a `u64`. The original uses `usize`, which only has 32 bits on some computers, so a third of the alpha values were wrong there.
- `src/etc/eac.rs`: the first byte of a block is the highest one, like in `etc2.rs` and in the specification. The original reads EAC blocks with one or two channels in the opposite order.
