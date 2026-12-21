/* Freestanding ARM EABI probe. Verifies /proc/<pid>/statm and /proc/<pid>/status
 * report guest-only VMA accounting for the calling process (excluding QEMU's
 * host ELF, heap, reserved_va holes and 128 MiB TCG code-gen buffer), track
 * mmap/touch/munmap deltas and sampled-on-read monotonic VmPeak/VmHWM, reset
 * VmHWM across fork(), and preserve Linux openat/cwd/O_NOFOLLOW/O_CLOEXEC/
 * O_WRONLY/nonexistent-TID semantics. */
enum {
    ARM_READ = 3,
    ARM_CLOSE = 6,
    ARM_UNLINK = 10,
    ARM_CHDIR = 12,
    ARM_GETPID = 20,
    ARM_SYMLINK = 83,
    ARM_MUNMAP = 91,
    ARM_WAIT4 = 114,
    ARM_CLONE = 120,
    ARM_MMAP2 = 192,
    ARM_FCNTL64 = 221,
    ARM_GETTID = 224,
    ARM_EXIT_GROUP = 248,
    ARM_OPENAT = 322,
    AT_FDCWD = -100,
    O_RDONLY = 0,
    O_WRONLY = 1,
    O_CREAT = 0x40,
    O_TRUNC = 0x200,
    O_DIRECTORY = 0x4000,
    O_NOFOLLOW = 0x8000,
    O_CLOEXEC = 0x80000,
    F_GETFD = 1,
    FD_CLOEXEC = 1,
    ENOENT = 2,
    EINTR = 4,
    EACCES = 13,
    ELOOP = 40,
    PROT_READ = 1,
    PROT_WRITE = 2,
    MAP_SHARED = 1,
    MAP_PRIVATE = 2,
    MAP_ANONYMOUS = 0x20,
    SIGCHLD = 17,
    PAGE_SIZE = 4096,
    ALLOC_BYTES = 4 * 1024 * 1024,
    ALLOC_KB = ALLOC_BYTES / 1024,
    ALLOC_PAGES = ALLOC_BYTES / PAGE_SIZE,
};

static int sys0(int nr)
{
    register int r0 asm("r0");
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "=r"(r0) : "r"(r7) : "memory");
    return r0;
}

static int sys1(int nr, int a)
{
    register int r0 asm("r0") = a;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0) : "r"(r7) : "memory");
    return r0;
}

static int sys2(int nr, int a, int b)
{
    register int r0 asm("r0") = a, r1 asm("r1") = b;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r7) : "memory");
    return r0;
}

static int sys3(int nr, int a, int b, int c)
{
    register int r0 asm("r0") = a, r1 asm("r1") = b, r2 asm("r2") = c;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r7) : "memory");
    return r0;
}

static int sys4(int nr, int a, int b, int c, int d)
{
    register int r0 asm("r0") = a, r1 asm("r1") = b, r2 asm("r2") = c;
    register int r3 asm("r3") = d;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r3), "r"(r7) : "memory");
    return r0;
}

static unsigned sys6(int nr, unsigned a, unsigned b, unsigned c,
                     unsigned d, unsigned e, unsigned f)
{
    register unsigned r0 asm("r0") = a, r1 asm("r1") = b, r2 asm("r2") = c;
    register unsigned r3 asm("r3") = d, r4 asm("r4") = e, r5 asm("r5") = f;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0)
                 : "r"(r1), "r"(r2), "r"(r3), "r"(r4), "r"(r5), "r"(r7)
                 : "memory");
    return r0;
}

static int read_file_at(int dirfd, const char *path, int extra_flags,
                        char *buf, int cap, int *cloexec_out)
{
    int fd = sys4(ARM_OPENAT, dirfd, (int)path, O_RDONLY | extra_flags, 0);
    if (fd < 0) {
        return fd;
    }
    if (cloexec_out) {
        int fdflags = sys2(ARM_FCNTL64, fd, F_GETFD);
        *cloexec_out = (fdflags >= 0 && (fdflags & FD_CLOEXEC)) ? 1 : 0;
    }
    int total = 0;
    while (total < cap - 1) {
        int n = sys3(ARM_READ, fd, (int)(buf + total), cap - 1 - total);
        if (n == -EINTR) {
            continue;
        }
        if (n <= 0) {
            break;
        }
        total += n;
    }
    sys1(ARM_CLOSE, fd);
    buf[total] = 0;
    return total;
}

static int append_str(char *out, int pos, const char *s)
{
    while (*s) {
        out[pos++] = *s++;
    }
    out[pos] = 0;
    return pos;
}

static int append_uint(char *out, int pos, unsigned u)
{
    static const unsigned pow10[] = {
        1000000000u, 100000000u, 10000000u, 1000000u, 100000u,
        10000u, 1000u, 100u, 10u, 1u
    };
    int started = 0;
    for (unsigned i = 0; i < sizeof(pow10) / sizeof(pow10[0]); i++) {
        unsigned d = 0;
        while (u >= pow10[i]) {
            u -= pow10[i];
            d++;
        }
        if (d || started || pow10[i] == 1u) {
            out[pos++] = (char)('0' + d);
            started = 1;
        }
    }
    out[pos] = 0;
    return pos;
}

static void fmt_proc_path(char *out, int pid, const char *leaf)
{
    int pos = append_str(out, 0, "/proc/");
    pos = append_uint(out, pos, (unsigned)pid);
    pos = append_str(out, pos, "/");
    append_str(out, pos, leaf);
}

static void fmt_task_path(char *out, int pid, int tid, const char *leaf)
{
    int pos = append_str(out, 0, "/proc/");
    pos = append_uint(out, pos, (unsigned)pid);
    pos = append_str(out, pos, "/task/");
    pos = append_uint(out, pos, (unsigned)tid);
    pos = append_str(out, pos, "/");
    append_str(out, pos, leaf);
}

struct statm_vals {
    unsigned size, rss, shared, text, lib, data, dt;
};

static int parse_statm(int dirfd, const char *path, struct statm_vals *out)
{
    char buf[256];
    int n = read_file_at(dirfd, path, O_CLOEXEC, buf, sizeof(buf), 0);
    if (n <= 0) {
        return -1;
    }
    unsigned vals[7];
    int i = 0;
    for (int col = 0; col < 7; col++) {
        while (i < n && (buf[i] == ' ' || buf[i] == '\t')) {
            i++;
        }
        if (i >= n || buf[i] < '0' || buf[i] > '9') {
            return -1;
        }
        unsigned v = 0;
        while (i < n && buf[i] >= '0' && buf[i] <= '9') {
            v = v * 10 + (unsigned)(buf[i] - '0');
            i++;
        }
        vals[col] = v;
    }
    out->size = vals[0];
    out->rss = vals[1];
    out->shared = vals[2];
    out->text = vals[3];
    out->lib = vals[4];
    out->data = vals[5];
    out->dt = vals[6];
    return 0;
}

static int parse_status_field(const char *buf, const char *key, unsigned *out)
{
    int klen = 0;
    while (key[klen]) {
        klen++;
    }
    const char *p = buf;
    while (*p) {
        int match = 1;
        for (int i = 0; i < klen; i++) {
            if (p[i] != key[i]) {
                match = 0;
                break;
            }
        }
        if (match) {
            p += klen;
            while (*p == ' ' || *p == '\t') {
                p++;
            }
            if (*p < '0' || *p > '9') {
                return -1;
            }
            unsigned v = 0;
            while (*p >= '0' && *p <= '9') {
                v = v * 10 + (unsigned)(*p - '0');
                p++;
            }
            *out = v;
            return 0;
        }
        while (*p && *p != '\n') {
            p++;
        }
        if (*p == '\n') {
            p++;
        }
    }
    return -1;
}

struct status_vals {
    unsigned pid, tgid, threads;
    unsigned vm_peak, vm_size, vm_hwm, vm_rss;
    unsigned rss_anon, rss_file, rss_shmem;
    unsigned vm_data, vm_stk, vm_exe, vm_lib, vm_swap;
};

static int read_status(int dirfd, const char *path, struct status_vals *st)
{
    static char buf[8192];
    int n = read_file_at(dirfd, path, O_CLOEXEC, buf, sizeof(buf), 0);
    if (n <= 0) {
        return -1;
    }
    if (parse_status_field(buf, "Pid:\t", &st->pid) != 0 ||
        parse_status_field(buf, "Tgid:\t", &st->tgid) != 0 ||
        parse_status_field(buf, "Threads:\t", &st->threads) != 0 ||
        parse_status_field(buf, "VmPeak:\t", &st->vm_peak) != 0 ||
        parse_status_field(buf, "VmSize:\t", &st->vm_size) != 0 ||
        parse_status_field(buf, "VmHWM:\t", &st->vm_hwm) != 0 ||
        parse_status_field(buf, "VmRSS:\t", &st->vm_rss) != 0 ||
        parse_status_field(buf, "RssAnon:\t", &st->rss_anon) != 0 ||
        parse_status_field(buf, "RssFile:\t", &st->rss_file) != 0 ||
        parse_status_field(buf, "RssShmem:\t", &st->rss_shmem) != 0 ||
        parse_status_field(buf, "VmData:\t", &st->vm_data) != 0 ||
        parse_status_field(buf, "VmStk:\t", &st->vm_stk) != 0 ||
        parse_status_field(buf, "VmExe:\t", &st->vm_exe) != 0 ||
        parse_status_field(buf, "VmLib:\t", &st->vm_lib) != 0 ||
        parse_status_field(buf, "VmSwap:\t", &st->vm_swap) != 0) {
        return -1;
    }
    return 0;
}

static int check_basic_bounds(const struct statm_vals *m,
                              const struct status_vals *s,
                              unsigned expected_pid)
{
    if (m->lib != 0 || m->dt != 0) {
        return 1;
    }
    if (m->size == 0 || m->rss == 0 || m->rss > m->size || m->shared > m->rss) {
        return 2;
    }
    /* Exclude QEMU's ~1 GiB reserved_va holes and 128 MiB TCG code-gen buffer
     * (freestanding probe is ~2051 pages VSZ, < 1024 pages RSS even with THP). */
    if (m->size >= 4096 || m->rss >= 1024) {
        return 3;
    }
    if (s->pid != expected_pid || s->tgid != expected_pid || s->threads < 1) {
        return 4;
    }
    if (s->vm_size != m->size * 4 || s->vm_rss != m->rss * 4) {
        return 5;
    }
    if (s->rss_anon + s->rss_file + s->rss_shmem != s->vm_rss) {
        return 6;
    }
    if (s->vm_peak < s->vm_size || s->vm_hwm < s->vm_rss) {
        return 7;
    }
    if (s->vm_stk < 4096 || s->vm_exe < 4) {
        return 8;
    }
    return 0;
}

static int check_edge_cases(int pid, int tid, unsigned expected_size)
{
    /* Valid /proc/<pid>/task/<tid>/statm succeeds; nonexistent TID fails ENOENT. */
    char task_ok[64], task_bad[64];
    fmt_task_path(task_ok, pid, tid, "statm");
    fmt_task_path(task_bad, pid, 99999999, "statm");
    struct statm_vals mt;
    if (parse_statm(AT_FDCWD, task_ok, &mt) != 0 || mt.size != expected_size) {
        return 1;
    }
    if (sys4(ARM_OPENAT, AT_FDCWD, (int)task_bad, O_RDONLY | O_CLOEXEC, 0) != -ENOENT) {
        return 2;
    }

    /* O_CLOEXEC preservation and O_WRONLY passthrough (must not return writable memfd). */
    char buf[128];
    int cloexec = -1;
    if (read_file_at(AT_FDCWD, "/proc/self/statm", O_CLOEXEC, buf, sizeof(buf), &cloexec) <= 0 ||
        cloexec != 1) {
        return 3;
    }
    if (read_file_at(AT_FDCWD, "/proc/self/statm", 0, buf, sizeof(buf), &cloexec) <= 0 ||
        cloexec != 0) {
        return 4;
    }
    int wfd = sys4(ARM_OPENAT, AT_FDCWD, (int)"/proc/self/statm", O_WRONLY, 0);
    if (wfd >= 0) {
        sys1(ARM_CLOSE, wfd);
        return 5;
    }
    if (wfd != -EACCES) {
        return 6;
    }

    /* O_NOFOLLOW on /proc/self/statm succeeds (self is not the final component),
     * while O_NOFOLLOW on a symlink directly to /proc/self/statm fails with ELOOP. */
    if (read_file_at(AT_FDCWD, "/proc/self/statm", O_NOFOLLOW | O_CLOEXEC,
                     buf, sizeof(buf), 0) <= 0) {
        return 7;
    }
    char link_path[64];
    int lpos = append_str(link_path, 0, "/tmp/nac-proc-statm-link-");
    append_uint(link_path, lpos, (unsigned)pid);
    sys1(ARM_UNLINK, (int)link_path);
    if (sys2(ARM_SYMLINK, (int)"/proc/self/statm", (int)link_path) == 0) {
        int lfd = sys4(ARM_OPENAT, AT_FDCWD, (int)link_path, O_RDONLY | O_NOFOLLOW, 0);
        sys1(ARM_UNLINK, (int)link_path);
        if (lfd >= 0) {
            sys1(ARM_CLOSE, lfd);
            return 8;
        }
        if (lfd != -ELOOP) {
            return 9;
        }
    }

    /* openat(proc_root_fd, "self/statm") virtualizes; openat(non_proc_dirfd, "statm")
     * while CWD is /proc/self must NOT hijack the non-procfs file. */
    int proc_root = sys4(ARM_OPENAT, AT_FDCWD, (int)"/proc",
                         O_RDONLY | O_DIRECTORY | O_CLOEXEC, 0);
    if (proc_root < 0) {
        return 10;
    }
    struct statm_vals mr;
    int mr_ok = (parse_statm(proc_root, "self/statm", &mr) == 0 &&
                 mr.size == expected_size);
    sys1(ARM_CLOSE, proc_root);
    if (!mr_ok) {
        return 11;
    }

    int tmp_dir = sys4(ARM_OPENAT, AT_FDCWD, (int)"/tmp",
                       O_RDONLY | O_DIRECTORY | O_CLOEXEC, 0);
    if (tmp_dir < 0) {
        return 12;
    }
    if (sys1(ARM_CHDIR, (int)"/proc/self") != 0) {
        sys1(ARM_CLOSE, tmp_dir);
        return 15;
    }
    /* CWD-relative open("statm") / open("status") inside /proc/self must virtualize. */
    struct statm_vals mc;
    struct status_vals sc;
    if (parse_statm(AT_FDCWD, "statm", &mc) != 0 ||
        read_status(AT_FDCWD, "status", &sc) != 0 ||
        mc.size != expected_size || sc.vm_size != expected_size * 4 ||
        sc.vm_rss >= 4096) {
        sys1(ARM_CLOSE, tmp_dir);
        return 16;
    }
    /* Make sure /tmp/statm does not exist, then openat(tmp_dir, "statm")
     * must return -ENOENT instead of being hijacked by CWD=/proc/self. */
    sys1(ARM_UNLINK, (int)"/tmp/statm");
    int hfd = sys4(ARM_OPENAT, tmp_dir, (int)"statm", O_RDONLY | O_CLOEXEC, 0);
    if (hfd >= 0) {
        sys1(ARM_CLOSE, hfd);
        sys1(ARM_CLOSE, tmp_dir);
        return 13;
    }
    if (hfd != -ENOENT) {
        sys1(ARM_CLOSE, tmp_dir);
        return 14;
    }
    sys1(ARM_CLOSE, tmp_dir);
    return 0;
}

static int run(void)
{
    int pid = sys0(ARM_GETPID);
    int tid = sys0(ARM_GETTID);
    if (pid <= 0 || tid <= 0) {
        return 1;
    }

    /* 1. Baseline /proc/self/statm and /proc/self/status. Warm up both readers
     * first so stack pages for parse_statm and read_status are already faulted. */
    struct statm_vals m0;
    struct status_vals s0;
    (void)parse_statm(AT_FDCWD, "/proc/self/statm", &m0);
    (void)read_status(AT_FDCWD, "/proc/self/status", &s0);
    if (parse_statm(AT_FDCWD, "/proc/self/statm", &m0) != 0 ||
        read_status(AT_FDCWD, "/proc/self/status", &s0) != 0) {
        return 2;
    }
    int rc = check_basic_bounds(&m0, &s0, (unsigned)pid);
    if (rc != 0) {
        return 10 + rc;
    }

    /* 2. Numeric /proc/<pid>, /proc/thread-self, and dirfd-relative openat. */
    char p_statm[64], p_status[64];
    fmt_proc_path(p_statm, pid, "statm");
    fmt_proc_path(p_status, pid, "status");
    struct statm_vals mp, mt, md;
    struct status_vals sp, st, sd;
    if (parse_statm(AT_FDCWD, p_statm, &mp) != 0 ||
        read_status(AT_FDCWD, p_status, &sp) != 0) {
        return 20;
    }
    if (mp.size != m0.size || sp.vm_size != s0.vm_size || sp.vm_rss >= 4096) {
        return 21;
    }
    if (parse_statm(AT_FDCWD, "/proc/thread-self/statm", &mt) != 0 ||
        read_status(AT_FDCWD, "/proc/thread-self/status", &st) != 0) {
        return 22;
    }
    if (mt.size != m0.size || st.vm_size != s0.vm_size || st.pid != (unsigned)pid) {
        return 23;
    }
    int dirfd = sys4(ARM_OPENAT, AT_FDCWD, (int)"/proc/self",
                     O_RDONLY | O_DIRECTORY | O_CLOEXEC, 0);
    if (dirfd < 0) {
        return 24;
    }
    int d_ok = (parse_statm(dirfd, "statm", &md) == 0 &&
                read_status(dirfd, "status", &sd) == 0);
    sys1(ARM_CLOSE, dirfd);
    if (!d_ok || md.size != m0.size || sd.vm_size != s0.vm_size) {
        return 25;
    }

    /* 3. Syscall semantics edge cases (TIDs, O_NOFOLLOW, O_CLOEXEC, O_WRONLY, CWD). */
    rc = check_edge_cases(pid, tid, m0.size);
    if (rc != 0) {
        return 90 + rc;
    }

    /* 4. mmap 4 MiB private anon: VmSize jumps by 4 MiB, VmRSS stays near baseline. */
    unsigned addr = sys6(ARM_MMAP2, 0, ALLOC_BYTES, PROT_READ | PROT_WRITE,
                         MAP_PRIVATE | MAP_ANONYMOUS, (unsigned)-1, 0);
    if (addr >= (unsigned)-4095) {
        return 30;
    }
    struct statm_vals m_mapped;
    struct status_vals s_mapped;
    if (parse_statm(AT_FDCWD, "/proc/self/statm", &m_mapped) != 0 ||
        read_status(AT_FDCWD, "/proc/self/status", &s_mapped) != 0) {
        return 31;
    }
    if (m_mapped.size < m0.size + ALLOC_PAGES - 4 ||
        m_mapped.size > m0.size + ALLOC_PAGES + 16) {
        return 32;
    }
    if (s_mapped.vm_rss > s0.vm_rss + 256) {
        return 33;
    }

    /* 5. Fault every page of the 4 MiB mapping: VmRSS, RssAnon and VmHWM rise by ~4 MiB. */
    volatile unsigned char *buf = (volatile unsigned char *)addr;
    for (unsigned off = 0; off < ALLOC_BYTES; off += PAGE_SIZE) {
        buf[off] = (unsigned char)(off >> 12);
    }
    struct statm_vals m_peak;
    struct status_vals s_peak;
    if (parse_statm(AT_FDCWD, p_statm, &m_peak) != 0 ||
        read_status(AT_FDCWD, p_status, &s_peak) != 0) {
        return 40;
    }
    if (m_peak.rss < m0.rss + ALLOC_PAGES - 16 ||
        m_peak.rss > m0.rss + ALLOC_PAGES + 64) {
        return 41;
    }
    if (s_peak.vm_rss < s0.vm_rss + ALLOC_KB - 64 ||
        s_peak.rss_anon < s0.rss_anon + ALLOC_KB - 64 ||
        s_peak.vm_hwm < s_peak.vm_rss ||
        s_peak.vm_peak < s_peak.vm_size ||
        s_peak.vm_rss >= 8192) {
        return 42;
    }

    /* 6. munmap: VmSize and VmRSS drop back, while VmPeak and VmHWM retain the peak. */
    if (sys2(ARM_MUNMAP, (int)addr, ALLOC_BYTES) != 0) {
        return 50;
    }
    struct statm_vals m_after;
    struct status_vals s_after;
    if (parse_statm(AT_FDCWD, "/proc/self/statm", &m_after) != 0 ||
        read_status(AT_FDCWD, "/proc/self/status", &s_after) != 0) {
        return 51;
    }
    if (m_after.size != m0.size || m_after.rss > m0.rss + 32) {
        return 52;
    }
    if (s_after.vm_rss > s0.vm_rss + 128 ||
        s_after.vm_hwm < s_peak.vm_hwm ||
        s_after.vm_hwm <= s_after.vm_rss + 3072 ||
        s_after.vm_peak < s_peak.vm_peak ||
        s_after.vm_peak <= s_after.vm_size + 3072) {
        return 53;
    }

    /* 7. MAP_SHARED|MAP_ANONYMOUS: counts in shared/RssShmem, excluded from VmData. */
    unsigned shm_len = 256 * 1024;
    unsigned shm_addr = sys6(ARM_MMAP2, 0, shm_len, PROT_READ | PROT_WRITE,
                             MAP_SHARED | MAP_ANONYMOUS, (unsigned)-1, 0);
    if (shm_addr >= (unsigned)-4095) {
        return 55;
    }
    volatile unsigned char *sbuf = (volatile unsigned char *)shm_addr;
    for (unsigned off = 0; off < shm_len; off += PAGE_SIZE) {
        sbuf[off] = 1;
    }
    struct statm_vals m_shm;
    struct status_vals s_shm;
    int shm_ok = (parse_statm(AT_FDCWD, "/proc/self/statm", &m_shm) == 0 &&
                  read_status(AT_FDCWD, "/proc/self/status", &s_shm) == 0);
    sys2(ARM_MUNMAP, (int)shm_addr, (int)shm_len);
    if (!shm_ok || m_shm.shared < m_after.shared + 60 ||
        s_shm.rss_shmem < s_after.rss_shmem + 240 ||
        s_shm.vm_data > s_after.vm_data + 16) {
        return 56;
    }

    /* 8. Fork a child: verify sampled-on-read VmHWM/VmPeak reset across fork(). */
    int child = sys4(ARM_CLONE, SIGCHLD, 0, 0, 0);
    if (child < 0) {
        return 60;
    }
    if (child == 0) {
        struct status_vals s_child;
        if (read_status(AT_FDCWD, "/proc/self/status", &s_child) != 0) {
            sys1(ARM_EXIT_GROUP, 70);
        }
        /* Child must not inherit parent's +4 MiB historical VmHWM/VmPeak. */
        if (s_child.vm_hwm >= s_peak.vm_hwm - 2048 ||
            s_child.vm_peak >= s_peak.vm_peak - 2048) {
            sys1(ARM_EXIT_GROUP, 71);
        }
        sys1(ARM_EXIT_GROUP, 0);
    }
    int wstatus = 0;
    if (sys4(ARM_WAIT4, child, (int)&wstatus, 0, 0) != child) {
        return 61;
    }
    if ((wstatus & 0x7f) != 0 || ((wstatus >> 8) & 0xff) != 0) {
        return 62;
    }

    return 0;
}

void _start(void)
{
    sys1(ARM_EXIT_GROUP, run());
}
