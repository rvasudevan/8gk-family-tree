# FlashFS

A **log-structured, extent-based filesystem** designed for SSDs — implemented in Rust as a userspace library and CLI that runs on a file-backed image.

This repository is **not** a family-tree project. It is a from-scratch SSD-oriented filesystem.

## Why it’s fast on flash

| Technique | Benefit on SSDs |
|---|---|
| Append-only **2 MiB segments** | Sequential programming; less random write amp |
| **Extent** maps (not per-block pointers) | Tiny metadata under streaming I/O |
| Copy-on-write inodes + **checkpoints** | No in-place metadata updates; atomic crash points |
| **4 KiB** alignment | Matches common NAND page size |
| CRC32 on every log record | Detects torn / corrupt records |

```
┌─────────────┐  ┌──────────┐  ┌────────────────────────────┐
│ Superblock  │  │ Segment  │  │ Segment N (append cursor)  │
│ + backup    │  │ headers  │  │ inodes · dirents · data    │
│ checkpoint ─┼─►│ …        │  │ … checkpoint               │
└─────────────┘  └──────────┘  └────────────────────────────┘
```

## Quick start

```bash
# Build
cargo build --release

# Format a 64 MiB image
./target/release/ssdfs mkfs ./disk.img --size 64M --label myvol

# Inspect
./target/release/ssdfs info ./disk.img

# Interactive shell
./target/release/ssdfs shell ./disk.img
# flashfs> mkdir /docs
# flashfs> write /docs/hello.txt hello from flash
# flashfs> cat /docs/hello.txt
# flashfs> ls /docs
# flashfs> sync

# Sequential write/read microbench
./target/release/ssdfs bench ./disk.img --bytes 8M --chunk 256K
```

## Library usage

```rust
use ssdfs::FlashFs;

let mut fs = FlashFs::format("disk.img", 64 * 1024 * 1024, "demo")?;
fs.mkdir("/data")?;
fs.write_all("/data/note.txt", b"ssd-friendly")?;
fs.sync()?;

let mut fs = FlashFs::mount("disk.img")?;
assert_eq!(fs.read_all("/data/note.txt")?, b"ssd-friendly");
```

## Layout

```
crates/
  ssdfs/       core library (format, mount, VFS ops)
  ssdfs-cli/   mkfs · info · shell · bench
```

## Status

MVP userspace image filesystem: create/read/write, directories, rename, truncate, checkpoint/remount. Not a kernel module and not FUSE-mounted yet — next steps could include FUSE, segment GC, and TRIM.

## License

MIT
