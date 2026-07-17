use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use ssdfs::FlashFs;

#[derive(Parser)]
#[command(
    name = "ssdfs",
    about = "FlashFS — log-structured filesystem optimized for SSDs",
    version
)]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Format a new FlashFS image
    Mkfs {
        /// Path to the image file
        image: PathBuf,
        /// Size with optional suffix K/M/G (default: 64M)
        #[arg(short, long, default_value = "64M")]
        size: String,
        /// Volume label
        #[arg(short, long, default_value = "flashfs")]
        label: String,
    },
    /// Print filesystem info
    Info {
        image: PathBuf,
    },
    /// Interactive shell against an image
    Shell {
        image: PathBuf,
    },
    /// Simple sequential write/read benchmark
    Bench {
        image: PathBuf,
        /// Total bytes to write (default: 8M)
        #[arg(short, long, default_value = "8M")]
        bytes: String,
        /// Chunk size per write (default: 256K)
        #[arg(short, long, default_value = "256K")]
        chunk: String,
    },
}

fn parse_size(s: &str) -> Result<u64> {
    let s = s.trim();
    let (num, mult) = match s.chars().last() {
        Some('K') | Some('k') => (&s[..s.len() - 1], 1024u64),
        Some('M') | Some('m') => (&s[..s.len() - 1], 1024 * 1024),
        Some('G') | Some('g') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1u64),
    };
    let n: u64 = num.parse().context("invalid size")?;
    Ok(n.saturating_mul(mult))
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Command::Mkfs { image, size, label } => {
            let size = parse_size(&size)?;
            let info = ssdfs::mkfs(&image, size, &label)?;
            println!(
                "Formatted {} as FlashFS v{} — {} segments × {} KiB, label=\"{}\"",
                image.display(),
                ssdfs::VERSION,
                info.segment_count,
                info.segment_size / 1024,
                info.label
            );
        }
        Command::Info { image } => {
            let fs = FlashFs::mount(&image)?;
            let i = fs.info();
            println!("label:          {}", i.label);
            println!("size:           {} bytes", i.size_bytes);
            println!("block_size:     {}", i.block_size);
            println!("segment_size:   {}", i.segment_size);
            println!("segments:       {}", i.segment_count);
            println!("free_segments:  {}", i.free_segments);
            println!("inodes:         {}", i.inode_count);
            println!("next_ino:       {}", i.next_ino);
            println!("generation:     {}", i.generation);
        }
        Command::Shell { image } => {
            let mut fs = FlashFs::mount(&image)?;
            println!("FlashFS shell — type 'help' for commands, 'quit' to exit");
            let stdin = io::stdin();
            loop {
                print!("flashfs> ");
                io::stdout().flush()?;
                let mut line = String::new();
                if stdin.read_line(&mut line)? == 0 {
                    break;
                }
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Err(e) = dispatch(&mut fs, line) {
                    eprintln!("error: {e}");
                }
            }
            fs.sync()?;
        }
        Command::Bench { image, bytes, chunk } => {
            let total = parse_size(&bytes)? as usize;
            let chunk = parse_size(&chunk)? as usize;
            if chunk == 0 || total == 0 {
                bail!("bytes and chunk must be > 0");
            }
            // Ensure image exists / is large enough.
            let need = (total as u64).saturating_mul(3).max(16 * 1024 * 1024);
            if !image.exists() {
                ssdfs::mkfs(&image, need, "bench")?;
            }
            let mut fs = FlashFs::mount(&image)?;
            let path = "/bench.bin";
            let _ = fs.unlink(path);
            let _ = fs.create(path);

            let payload = vec![0x5Au8; chunk];
            let t0 = Instant::now();
            let mut written = 0usize;
            while written < total {
                let n = (total - written).min(chunk);
                fs.write(path, written as u64, &payload[..n])?;
                written += n;
            }
            fs.sync()?;
            let write_dt = t0.elapsed();

            let t1 = Instant::now();
            let mut read = 0usize;
            while read < total {
                let n = (total - read).min(chunk);
                let got = fs.read(path, read as u64, n)?;
                if got.len() != n {
                    bail!("short read at offset {read}");
                }
                read += n;
            }
            let read_dt = t1.elapsed();

            let w_mibs = (total as f64 / (1024.0 * 1024.0)) / write_dt.as_secs_f64().max(1e-9);
            let r_mibs = (total as f64 / (1024.0 * 1024.0)) / read_dt.as_secs_f64().max(1e-9);
            println!("wrote {total} bytes in {write_dt:?} ({w_mibs:.1} MiB/s)");
            println!("read  {total} bytes in {read_dt:?} ({r_mibs:.1} MiB/s)");
        }
    }
    Ok(())
}

fn dispatch(fs: &mut FlashFs, line: &str) -> Result<()> {
    let mut parts = line.split_whitespace();
    let cmd = parts.next().unwrap_or("");
    match cmd {
        "help" => {
            println!("commands:");
            println!("  ls [path]              list directory");
            println!("  cat <path>             read file as utf-8");
            println!("  write <path> <text>    create/overwrite file with text");
            println!("  mkdir <path>           create directory");
            println!("  rm <path>              unlink file");
            println!("  rmdir <path>           remove empty directory");
            println!("  mv <from> <to>         rename");
            println!("  stat <path>            show inode");
            println!("  info                   filesystem info");
            println!("  sync                   checkpoint");
            println!("  quit                   exit");
        }
        "quit" | "exit" => std::process::exit(0),
        "ls" => {
            let path = parts.next().unwrap_or("/");
            for e in fs.readdir(path)? {
                let kind = match e.file_type {
                    ssdfs::FileType::Directory => "dir ",
                    ssdfs::FileType::Regular => "file",
                };
                println!("{kind}  {:>6}  {}", e.ino, e.name);
            }
        }
        "cat" => {
            let path = parts.next().context("usage: cat <path>")?;
            let data = fs.read_all(path)?;
            match String::from_utf8(data) {
                Ok(s) => print!("{s}"),
                Err(e) => {
                    let b = e.into_bytes();
                    io::stdout().write_all(&b)?;
                }
            }
            if !line.ends_with('\n') {
                println!();
            }
        }
        "write" => {
            let path = parts.next().context("usage: write <path> <text>")?;
            let text = parts.collect::<Vec<_>>().join(" ");
            fs.write_all(path, text.as_bytes())?;
            println!("ok ({} bytes)", text.len());
        }
        "mkdir" => {
            let path = parts.next().context("usage: mkdir <path>")?;
            fs.mkdir(path)?;
            println!("ok");
        }
        "rm" => {
            let path = parts.next().context("usage: rm <path>")?;
            fs.unlink(path)?;
            println!("ok");
        }
        "rmdir" => {
            let path = parts.next().context("usage: rmdir <path>")?;
            fs.rmdir(path)?;
            println!("ok");
        }
        "mv" => {
            let from = parts.next().context("usage: mv <from> <to>")?;
            let to = parts.next().context("usage: mv <from> <to>")?;
            fs.rename(from, to)?;
            println!("ok");
        }
        "stat" => {
            let path = parts.next().context("usage: stat <path>")?;
            let st = fs.stat(path)?;
            println!(
                "ino={} type={:?} size={} nlink={} extents={}",
                st.ino,
                st.file_type,
                st.size,
                st.nlink,
                st.extents.len()
            );
        }
        "info" => {
            let i = fs.info();
            println!(
                "label={} inodes={} free_segments={} gen={}",
                i.label, i.inode_count, i.free_segments, i.generation
            );
        }
        "sync" => {
            fs.sync()?;
            println!("ok");
        }
        other => bail!("unknown command: {other} (try help)"),
    }
    Ok(())
}
