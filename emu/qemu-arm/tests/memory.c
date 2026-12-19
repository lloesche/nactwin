/* Freestanding ARM EABI. Verifies per-thread interpreter RSS stays bounded,
 * thread churn does not leak memory, and shared CP15 metadata (TPIDRURO via
 * MRC p15) remains readable and isolated per thread across multiple waves. */
enum {
    ARM_EXIT = 1, ARM_READ = 3, ARM_CLOSE = 6, ARM_CLONE = 120,
    ARM_FUTEX = 240, ARM_EXIT_GROUP = 248, ARM_OPENAT = 322,
    AT_FDCWD = -100, O_RDONLY = 0,
    CLONE_VM = 0x100, CLONE_FS = 0x200, CLONE_FILES = 0x400,
    CLONE_SIGHAND = 0x800, CLONE_THREAD = 0x10000, CLONE_SYSVSEM = 0x40000,
    CLONE_SETTLS = 0x80000, CLONE_CHILD_CLEARTID = 0x200000,
    FUTEX_WAIT = 0, FUTEX_WAKE = 1,
    /* 64 threads gives > 1 THP (512 pages) of slack above the ~20 pages/thread
     * patched footprint while still catching an ARM_MAX_VQ=16 regression (~38 pages/thread). */
    NTHREADS = 64,
    /* Unpatched qemu-arm uses ~740 KiB/thread; shared cp_regs + ARM_MAX_VQ=1 +
     * smaller jump cache stays well below 128 KiB/thread. */
    MAX_PAGES_PER_THREAD = 32,
    /* Slack above Wave 1 high-water mark after 2 more waves (128 thread exits). */
    MAX_CHURN_GROWTH_PAGES = 512,
};

static unsigned char stacks[NTHREADS][4096] __attribute__((aligned(16)));
static int child_tids[NTHREADS];
static unsigned observed_tls[NTHREADS];
static unsigned observed_urw[NTHREADS];
static int ready_count;
static int release_flag;

static int sys1(int nr, int a)
{
    register int r0 asm("r0") = a;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0) : "r"(r7) : "memory");
    return r0;
}

static int sys3(int nr, int a, int b, int c)
{
    register int r0 asm("r0") = a, r1 asm("r1") = b, r2 asm("r2") = c;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r7) : "memory");
    return r0;
}

static int futex(int *addr, int op, int val)
{
    register int r0 asm("r0") = (int)addr;
    register int r1 asm("r1") = op;
    register int r2 asm("r2") = val;
    register int r3 asm("r3") = 0;
    register int r7 asm("r7") = ARM_FUTEX;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r3), "r"(r7) : "memory");
    return r0;
}

/* Both TPIDRURO and TPIDRURW go through do_coproc_insn() -> get_arm_cp_reginfo(s->cp_regs)
 * on first translation by a cloned thread, verifying the shared cp_regs lookup and
 * per-thread CPUARMState isolation. */
static unsigned read_tpidruro(void)
{
    unsigned v;
    asm volatile("mrc p15, 0, %0, c13, c0, 3" : "=r"(v));
    return v;
}

static unsigned roundtrip_tpidrurw(unsigned val)
{
    unsigned out;
    asm volatile("mcr p15, 0, %0, c13, c0, 2" : : "r"(val));
    asm volatile("mrc p15, 0, %0, c13, c0, 2" : "=r"(out));
    return out;
}

static int read_rss_pages(void)
{
    char buf[128];
    int fd = sys3(ARM_OPENAT, AT_FDCWD, (int)"/proc/self/statm", O_RDONLY);
    if (fd < 0) {
        return -1;
    }
    int n = sys3(ARM_READ, fd, (int)buf, sizeof(buf) - 1);
    sys1(ARM_CLOSE, fd);
    if (n <= 0) {
        return -1;
    }
    buf[n] = 0;
    int i = 0;
    while (i < n && buf[i] != ' ') {
        i++;
    }
    while (i < n && buf[i] == ' ') {
        i++;
    }
    int pages = 0;
    while (i < n && buf[i] >= '0' && buf[i] <= '9') {
        pages = pages * 10 + (buf[i] - '0');
        i++;
    }
    return pages > 0 ? pages : -1;
}

static void __attribute__((used, noreturn)) worker_entry(int idx)
{
    unsigned tls = read_tpidruro();
    observed_tls[idx] = tls;
    observed_urw[idx] = roundtrip_tpidrurw(tls ^ 0x5a5a5a5au);
    if (__atomic_add_fetch(&ready_count, 1, __ATOMIC_SEQ_CST) == NTHREADS) {
        futex(&ready_count, FUTEX_WAKE, 1);
    }
    while (!__atomic_load_n(&release_flag, __ATOMIC_ACQUIRE)) {
        futex(&release_flag, FUTEX_WAIT, 0);
    }
    sys1(ARM_EXIT, 0);
    __builtin_unreachable();
}

static int spawn_worker(int idx, unsigned tls_val)
{
    unsigned flags = CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND |
                     CLONE_THREAD | CLONE_SYSVSEM | CLONE_SETTLS |
                     CLONE_CHILD_CLEARTID;
    /* Place idx on the child stack (keeping 8-byte ARM EABI stack alignment)
     * so the child reads it without touching shared registers across clone(). */
    unsigned *sp = (unsigned *)&stacks[idx][4096];
    sp -= 2;
    sp[0] = (unsigned)idx;

    __atomic_store_n(&child_tids[idx], 1, __ATOMIC_RELAXED);
    register unsigned r0 asm("r0") = flags;
    register void *r1 asm("r1") = sp;
    register int *r2 asm("r2") = 0;
    register unsigned r3 asm("r3") = tls_val;
    register int *r4 asm("r4") = &child_tids[idx];
    register int r7 asm("r7") = ARM_CLONE;
    asm volatile(
        "svc 0\n"
        "cmp r0, #0\n"
        "bne 1f\n"
        "ldr r0, [sp]\n"
        "b worker_entry\n"
        "1:\n"
        : "+r"(r0)
        : "r"(r1), "r"(r2), "r"(r3), "r"(r4), "r"(r7)
        : "memory", "cc"
    );
    return (int)r0;
}

static int run_wave(unsigned base_tls, int *peak_rss)
{
    __atomic_store_n(&ready_count, 0, __ATOMIC_RELEASE);
    __atomic_store_n(&release_flag, 0, __ATOMIC_RELEASE);

    for (int i = 0; i < NTHREADS; i++) {
        observed_tls[i] = 0;
        observed_urw[i] = 0;
        int tid = spawn_worker(i, base_tls + (unsigned)i);
        if (tid <= 0) {
            return 1;
        }
    }
    for (;;) {
        int cur = __atomic_load_n(&ready_count, __ATOMIC_ACQUIRE);
        if (cur == NTHREADS) {
            break;
        }
        futex(&ready_count, FUTEX_WAIT, cur);
    }
    for (int i = 0; i < NTHREADS; i++) {
        unsigned expected = base_tls + (unsigned)i;
        if (observed_tls[i] != expected || observed_urw[i] != (expected ^ 0x5a5a5a5au)) {
            return 2;
        }
    }
    if (peak_rss) {
        *peak_rss = read_rss_pages();
        if (*peak_rss < 0) {
            return 3;
        }
    }
    __atomic_store_n(&release_flag, 1, __ATOMIC_RELEASE);
    futex(&release_flag, FUTEX_WAKE, NTHREADS);

    for (int i = 0; i < NTHREADS; i++) {
        for (;;) {
            int tid = __atomic_load_n(&child_tids[i], __ATOMIC_ACQUIRE);
            if (tid == 0) {
                break;
            }
            futex(&child_tids[i], FUTEX_WAIT, tid);
        }
    }
    return 0;
}

static int run(void)
{
    int rss0 = read_rss_pages();
    int rss_wave1 = 0, rss_wave3 = 0;
    if (rss0 < 0) {
        return 10;
    }

    int rc = run_wave(0x12340000u, &rss_wave1);
    if (rc) {
        return 20 + rc;
    }
    if (rss_wave1 - rss0 > NTHREADS * MAX_PAGES_PER_THREAD) {
        return 30;
    }

    rc = run_wave(0x23450000u, 0);
    if (rc) {
        return 40 + rc;
    }
    rc = run_wave(0x34560000u, &rss_wave3);
    if (rc) {
        return 50 + rc;
    }
    if (rss_wave3 > rss_wave1 + MAX_CHURN_GROWTH_PAGES) {
        return 60;
    }
    return 0;
}

void _start(void)
{
    sys1(ARM_EXIT_GROUP, run());
}
