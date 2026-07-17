use ssdfs::FlashFs;
use tempfile::NamedTempFile;

fn image_path() -> (NamedTempFile, std::path::PathBuf) {
    let tmp = NamedTempFile::new().unwrap();
    let path = tmp.path().to_path_buf();
    (tmp, path)
}

#[test]
fn format_create_write_read_persist() {
    let (_tmp, path) = image_path();
    let size = 32 * 1024 * 1024; // 32 MiB

    {
        let mut fs = FlashFs::format(&path, size, "testvol").unwrap();
        fs.mkdir("/docs").unwrap();
        fs.create("/docs/hello.txt").unwrap();
        fs.write("/docs/hello.txt", 0, b"hello flash").unwrap();
        fs.sync().unwrap();
    }

    {
        let mut fs = FlashFs::mount(&path).unwrap();
        let info = fs.info();
        assert_eq!(info.label, "testvol");
        assert_eq!(info.block_size, 4096);
        assert_eq!(info.segment_size, 2 * 1024 * 1024);

        let data = fs.read_all("/docs/hello.txt").unwrap();
        assert_eq!(data, b"hello flash");

        let entries = fs.readdir("/docs").unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "hello.txt");
    }
}

#[test]
fn overwrite_extent_and_truncate() {
    let (_tmp, path) = image_path();
    let mut fs = FlashFs::format(&path, 16 * 1024 * 1024, "ov").unwrap();
    fs.write_all("/a.bin", b"AAAAAAAAAA").unwrap();
    fs.write("/a.bin", 2, b"BB").unwrap();
    let data = fs.read_all("/a.bin").unwrap();
    assert_eq!(&data, b"AABBAAAAAA");
    fs.truncate("/a.bin", 4).unwrap();
    let data = fs.read_all("/a.bin").unwrap();
    assert_eq!(&data, b"AABB");
}

#[test]
fn mkdir_rmdir_unlink_rename() {
    let (_tmp, path) = image_path();
    let mut fs = FlashFs::format(&path, 16 * 1024 * 1024, "ops").unwrap();
    fs.mkdir("/d").unwrap();
    fs.create("/d/x").unwrap();
    fs.write_all("/d/x", b"1").unwrap();
    fs.rename("/d/x", "/d/y").unwrap();
    assert!(fs.read_all("/d/x").is_err());
    assert_eq!(fs.read_all("/d/y").unwrap(), b"1");
    fs.unlink("/d/y").unwrap();
    fs.rmdir("/d").unwrap();
    assert!(fs.readdir("/d").is_err());
}

#[test]
fn large_sequential_write() {
    let (_tmp, path) = image_path();
    let mut fs = FlashFs::format(&path, 64 * 1024 * 1024, "big").unwrap();
    fs.create("/big.bin").unwrap();
    let chunk = vec![0xABu8; 256 * 1024];
    let mut offset = 0u64;
    for _ in 0..8 {
        fs.write("/big.bin", offset, &chunk).unwrap();
        offset += chunk.len() as u64;
    }
    fs.sync().unwrap();
    let got = fs.read("/big.bin", 0, 16).unwrap();
    assert_eq!(got, vec![0xAB; 16]);
    let st = fs.stat("/big.bin").unwrap();
    assert_eq!(st.size, 2 * 1024 * 1024);
}
