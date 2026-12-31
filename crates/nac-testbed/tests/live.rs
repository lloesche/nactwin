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
    // `/mnt/oip_rw_data` is the writable UBIFS volume (`ubi0_60`) on NAND.
    let nand_synced = "/mnt/oip_rw_data/nac-testbed-nand-synced.txt";
    let nand_unsynced = "/mnt/oip_rw_data/nac-testbed-nand-unsynced.txt";

    // Confirm eMMC read-write datastore and NAND UBIFS are mounted before writing.
    let mp_emmc =
        unit.exec("grep -q ' /mnt/mmc_ovip_rw ' /proc/mounts", Duration::from_secs(10)).unwrap();
    assert_eq!(mp_emmc.exit_code, 0, "eMMC not mounted: {}", mp_emmc.stdout);
    let mp_nand = unit
        .exec("grep -q ' /mnt/oip_rw_data ubifs ' /proc/mounts", Duration::from_secs(10))
        .unwrap();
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

/// Each write to the eMMC stops the whole machine, and programs of the unit crash by their
/// watchdogs if that takes long. So the pieces it is written in have to be quick, and still in the
/// image before the guest is told that they are written.
#[test]
#[ignore = "requires a prepared read-only test machine (set NACTWIN_TEST_MACHINE)"]
fn large_emmc_write_never_freezes_the_unit_and_survives_a_power_cut() {
    const SOURCE: &str = "/tmp/nac-testbed-12mb.bin";
    const COPY: &str = "/mnt/mmc_ovip_rw/nac-testbed-12mb.bin";
    const BEAT: Duration = Duration::from_millis(200);
    /// Far more than a beat on a busy host, far less than the unit's watchdogs allow.
    const LONGEST_GAP: Duration = Duration::from_secs(1);

    let mut unit = TestUnit::start().expect("start test unit");
    let run = |unit: &TestUnit, command: &str| {
        let out = unit.exec(command, Duration::from_secs(180)).expect(command);
        assert_eq!(out.exit_code, 0, "{command}: {}", out.stdout);
        out.stdout
    };

    run(&unit, &format!("dd if=/dev/urandom of={SOURCE} bs=1M count=12 2>&1"));
    let written = run(&unit, &format!("sha256sum < {SOURCE}"));

    // A heartbeat logs the uptime from before the write until after it.
    run(
        &unit,
        &format!(
            "(while [ ! -e /tmp/beat-stop ]; do cat /proc/uptime; usleep {}; done) \
             > /tmp/beat 2>&1 < /dev/null &",
            BEAT.as_micros()
        ),
    );
    let write = Instant::now();
    run(&unit, &format!("sleep 1; cp {SOURCE} {COPY} && sync && sleep 1"));
    let write = write.elapsed() - Duration::from_secs(2);
    let beats: Vec<f64> = run(&unit, "touch /tmp/beat-stop; cat /tmp/beat")
        .lines()
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect();
    assert!(beats.len() > 5, "the heartbeat didn't run: {beats:?}");
    let longest = beats.windows(2).map(|pair| pair[1] - pair[0]).fold(0.0, f64::max);
    eprintln!("nac-testbed: 12 MiB to the eMMC took {write:.2?}, longest gap {longest:.2}s");
    assert!(longest < LONGEST_GAP.as_secs_f64(), "the unit stood still for {longest:.2}s");

    unit.reboot().expect("cut power and reboot on same overlay");
    assert_eq!(run(&unit, &format!("sha256sum < {COPY}")), written, "synced data was lost");
}

#[test]
#[ignore = "requires a prepared read-only test machine (set NACTWIN_TEST_MACHINE)"]
fn root_starts_read_only_and_remount_rw_write_remount_ro_persists_across_power_cut() {
    let mut unit = TestUnit::start().expect("start test unit");
    let marker = "/etc/nac-testbed-root-ro.txt";

    // `/` starts read-only, matching the real unit's read-only UBIFS root.
    assert_root_mount_option(&unit, "ro", "at initial boot");
    let ro_write = unit
        .exec(&format!("printf 'blocked\\n' > {marker}"), Duration::from_secs(10))
        .expect("probe read-only write");
    assert_ne!(ro_write.exit_code, 0, "writing to read-only / must fail: {}", ro_write.stdout);

    // Remount writable, write and sync a file, then remount read-only again (no EBUSY).
    let remount_rw = unit.exec("mount -o remount,rw / 2>&1", Duration::from_secs(10)).unwrap();
    assert_eq!(remount_rw.exit_code, 0, "remount,rw failed: {}", remount_rw.stdout);
    assert_root_mount_option(&unit, "rw", "after remount,rw");

    let write = unit
        .exec(&format!("printf 'persisted-root-ro\\n' > {marker} && sync"), Duration::from_secs(15))
        .expect("write marker on rw /");
    assert_eq!(write.exit_code, 0, "write on rw / failed: {}", write.stdout);

    let remount_ro = unit.exec("mount -o remount,ro / 2>&1", Duration::from_secs(10)).unwrap();
    assert_eq!(remount_ro.exit_code, 0, "remount,ro failed: {}", remount_ro.stdout);
    assert_root_mount_option(&unit, "ro", "after remount,ro");

    let ro_write_after = unit
        .exec(&format!("printf 'blocked-again\\n' > {marker}"), Duration::from_secs(10))
        .expect("probe read-only write after remount,ro");
    assert_ne!(
        ro_write_after.exit_code, 0,
        "writing to / after remount,ro must fail: {}",
        ro_write_after.stdout
    );

    // Cut 12 V power and reboot on the same overlay: `/` is read-only again and the file persists.
    unit.cut_power().expect("cut power");
    unit.reboot().expect("reboot on same overlay");

    assert_root_mount_option(&unit, "ro", "after reboot");
    let persisted = unit.exec(&format!("cat {marker}"), Duration::from_secs(20)).unwrap();
    assert_eq!(persisted.exit_code, 0, "marker file must persist across power cut");
    assert_eq!(persisted.stdout, "persisted-root-ro\n");
}

fn assert_root_mount_option(unit: &TestUnit, expected: &str, when: &str) {
    let out = unit
        .exec(
            "awk '$2 == \"/\" { opts=$4 } END { print opts }' /proc/mounts",
            Duration::from_secs(10),
        )
        .expect("read /proc/mounts");
    assert_eq!(out.exit_code, 0, "awk /proc/mounts failed: {}", out.stdout);
    let opts = out.stdout.trim();
    assert!(
        opts.split(',').any(|opt| opt == expected),
        "expected `/` to have mount option `{expected}` {when}, got `{opts}`"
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
