//! Live integration tests for `nac-testbed` against a prepared read-only test machine.
//!
//! Run with:
//! ```text
//! NACTWIN_TEST_MACHINE=<path> cargo test -p nac-testbed --test live -- --ignored --nocapture
//! ```

use std::time::{Duration, Instant};

use nac_testbed::{AidResponse, DriveButton, Ignition, Screen, TestUnit};

#[test]
#[ignore = "requires a prepared read-only test machine (set NACTWIN_TEST_MACHINE)"]
fn boots_runs_commands_uploads_5mb_controls_car_taps_and_captures_both_screens() {
    let t_boot = Instant::now();
    let unit = TestUnit::start().expect("start test unit");
    eprintln!("nac-testbed: boot to operational took {:.2}s", t_boot.elapsed().as_secs_f64());

    // 1. Run commands with and without trailing newlines.
    let out = unit.exec("uname -m", Duration::from_secs(10)).expect("exec uname");
    assert_eq!(out.exit_code, 0);
    assert!(!out.stdout.trim().is_empty());

    let no_nl = unit.exec("printf 'no-newline'", Duration::from_secs(10)).expect("exec printf");
    assert_eq!(no_nl.exit_code, 0);
    assert_eq!(no_nl.stdout, "no-newline");

    // 2. Upload a small file and verify contents & permissions.
    let payload = b"hello from nac-testbed\n";
    unit.put_bytes(payload, "/tmp/nac-testbed-probe.txt", 0o644, Duration::from_secs(15))
        .expect("put small file");
    let cat = unit.exec("cat /tmp/nac-testbed-probe.txt", Duration::from_secs(10)).unwrap();
    assert_eq!(cat.exit_code, 0);
    assert_eq!(cat.stdout, "hello from nac-testbed\n");

    // 3. Measure 5 MiB varied-byte binary upload timing and verify exact SHA-256 checksum.
    let mut state: u32 = 0x1234_5678;
    let five_mb: Vec<u8> = (0..5 * 1024 * 1024)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect();
    let expected_sha256 = sha256_hex(&five_mb);
    let t0 = Instant::now();
    unit.put_bytes(&five_mb, "/tmp/nac-testbed-5mb.bin", 0o755, Duration::from_secs(120))
        .expect("put 5 MiB file");
    let elapsed = t0.elapsed();
    eprintln!("nac-testbed: 5 MiB put_bytes took {:.2}s", elapsed.as_secs_f64());
    let sum = unit.exec("sha256sum /tmp/nac-testbed-5mb.bin", Duration::from_secs(20)).unwrap();
    assert_eq!(sum.exit_code, 0, "sha256sum failed: {}", sum.stdout);
    assert_eq!(
        sum.stdout.split_whitespace().next(),
        Some(expected_sha256.as_str()),
        "5 MiB SHA-256 mismatch"
    );

    // 4. Set car state and driving-aid responses.
    unit.set_car(|car| {
        car.set_ignition(Ignition::On);
        car.set_speed_kmh(65.0);
        car.set_rpm(1900);
        car.set_handbrake(false);
    })
    .expect("set car");
    unit.answer(DriveButton::StopStart, AidResponse::Fault).expect("set aid response");

    // 5. Tap touchscreen and capture both LVDS1 and LVDS2 PNGs.
    unit.tap(400, 240).expect("tap touchscreen");
    let touch_png = unit.screenshot(Screen::Touch).expect("touchscreen PNG");
    let cluster_png = unit.screenshot(Screen::Cluster).expect("cluster PNG");
    assert!(touch_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(cluster_png.starts_with(b"\x89PNG\r\n\x1a\n"));
}

#[test]
#[ignore = "requires a prepared read-only test machine (set NACTWIN_TEST_MACHINE)"]
fn cut_power_keeps_flushed_data_and_loses_unflushed_data_on_emmc_and_nand() {
    let mut unit = TestUnit::start().expect("start test unit");

    let emmc_synced = "/mnt/mmc_ovip_rw/nac-testbed-synced.txt";
    let emmc_unsynced = "/mnt/mmc_ovip_rw/nac-testbed-unsynced.txt";
    // `/etc` is backed by the writable UBIFS overlay on NAND (where drop-ins and coding live).
    let nand_synced = "/etc/nac-testbed-nand-synced.txt";
    let nand_unsynced = "/etc/nac-testbed-nand-unsynced.txt";

    // Confirm eMMC read-write datastore and NAND UBIFS are mounted before writing.
    let mp_emmc =
        unit.exec("grep -q ' /mnt/mmc_ovip_rw ' /proc/mounts", Duration::from_secs(10)).unwrap();
    assert_eq!(mp_emmc.exit_code, 0, "eMMC not mounted: {}", mp_emmc.stdout);
    let mp_nand = unit.exec("grep -q ' ubifs ' /proc/mounts", Duration::from_secs(10)).unwrap();
    assert_eq!(mp_nand.exit_code, 0, "NAND UBIFS not mounted: {}", mp_nand.stdout);

    // Write and explicitly sync one file on eMMC and one on NAND UBIFS.
    let out = unit
        .exec(
            &format!(
                "printf 'emmc-flushed\\n' > {emmc_synced} && \
                 printf 'nand-flushed\\n' > {nand_synced} && sync"
            ),
            Duration::from_secs(15),
        )
        .expect("write flushed files");
    assert_eq!(out.exit_code, 0, "stdout: {}", out.stdout);

    // Write unflushed files on both eMMC and NAND without sync, then immediately cut 12 V power.
    let out = unit
        .exec(
            &format!(
                "printf 'emmc-unflushed\\n' > {emmc_unsynced} && \
                 printf 'nand-unflushed\\n' > {nand_unsynced}"
            ),
            Duration::from_secs(10),
        )
        .expect("write unflushed files");
    assert_eq!(out.exit_code, 0, "stdout: {}", out.stdout);

    unit.cut_power().expect("cut power");
    unit.reboot().expect("reboot on same overlay");

    // Flushed files on both eMMC and NAND must survive intact.
    let kept_emmc = unit.exec(&format!("cat {emmc_synced}"), Duration::from_secs(20)).unwrap();
    assert_eq!(kept_emmc.exit_code, 0, "flushed eMMC file should survive power cut");
    assert_eq!(kept_emmc.stdout, "emmc-flushed\n");

    let kept_nand = unit.exec(&format!("cat {nand_synced}"), Duration::from_secs(20)).unwrap();
    assert_eq!(kept_nand.exit_code, 0, "flushed NAND file should survive power cut");
    assert_eq!(kept_nand.stdout, "nand-flushed\n");

    // Unflushed files on both eMMC and NAND must not survive with their written payload.
    let lost_emmc = unit
        .exec(
            &format!("if [ -f {emmc_unsynced} ]; then cat {emmc_unsynced}; else echo MISSING; fi"),
            Duration::from_secs(20),
        )
        .unwrap();
    assert_eq!(lost_emmc.exit_code, 0);
    assert_ne!(
        lost_emmc.stdout, "emmc-unflushed\n",
        "unflushed eMMC data must not survive an immediate power cut"
    );

    let lost_nand = unit
        .exec(
            &format!("if [ -f {nand_unsynced} ]; then cat {nand_unsynced}; else echo MISSING; fi"),
            Duration::from_secs(20),
        )
        .unwrap();
    assert_eq!(lost_nand.exit_code, 0);
    assert_ne!(
        lost_nand.stdout, "nand-unflushed\n",
        "unflushed NAND data must not survive an immediate power cut"
    );
}

/// Pure-Rust SHA-256 returning lowercase hex (FIPS 180-4), avoiding an extra test dependency.
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for block in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(out, "{word:08x}");
    }
    out
}
