/* Freestanding ARM EABI. Verifies per-thread interpreter RSS stays bounded,
 * thread churn does not leak memory, and shared CP15 metadata (TPIDRURO via
 * MRC p15) remains readable and isolated per thread across multiple waves. */
enum {
    ARM_EXIT = 1, ARM_WRITE = 4, ARM_GETRUSAGE = 77, ARM_CLONE = 120,
    ARM_NANOSLEEP = 162, ARM_FUTEX = 240, ARM_EXIT_GROUP = 248,
    RUSAGE_SELF = 0,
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
    /* The heap takes a few waves to reach its size. After those, CHURN_WAVES more (1,280 thread
     * exits) add some 100 pages at most; a leak of 2 KiB per thread exceeds the limit. */
    WARM_UP_WAVES = 4,
    CHURN_WAVES = 20,
    MAX_CHURN_GROWTH_PAGES = 512,
    /* QEMU wakes the waiter for an exiting thread before it frees the thread's CPU, partly in
     * an RCU callback. Without a pause a wave overlaps with the one before it, by an amount
     * that depends on the host's scheduling, and the peak grows without a leak. */
    TEARDOWN_NS = 100 * 1000 * 1000,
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

static int sys2(int nr, int a, int b)
{
    register int r0 asm("r0") = a, r1 asm("r1") = b;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r7) : "memory");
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

static int futex(int *addr, int op, int val)
{
    return sys4(ARM_FUTEX, (int)addr, op, val, 0);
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

/* Measure host interpreter peak RSS via getrusage(RUSAGE_SELF) (ru_maxrss in
 * KiB at word 4 of ARM32 struct rusage): /proc/self/statm reports guest-only
 * VMAs and intentionally excludes QEMU's per-thread host allocations. */
static int read_rss_pages(void)
{
    int rusage[18];
    if (sys2(ARM_GETRUSAGE, RUSAGE_SELF, (int)rusage) != 0) {
        return -1;
    }
    int kb = rusage[4];
    return kb > 0 ? kb / 4 : -1;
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
    *peak_rss = read_rss_pages();
    if (*peak_rss < 0) {
        return 3;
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
    int pause[2] = { 0, TEARDOWN_NS };
    sys2(ARM_NANOSLEEP, (int)pause, 0);
    return 0;
}

/* Prints a measurement, so that a failure shows by how much. */
static void report(const char *what, unsigned pages)
{
    static const unsigned pow10[] = { 1000000, 100000, 10000, 1000, 100, 10, 1 };
    char line[64];
    int len = 0;

    while (*what) {
        line[len++] = *what++;
    }
    for (unsigned i = 0; i < sizeof(pow10) / sizeof(pow10[0]); i++) {
        char digit = '0';
        while (pages >= pow10[i]) {
            pages -= pow10[i];
            digit++;
        }
        line[len++] = digit;
    }
    line[len++] = '\n';
    sys4(ARM_WRITE, 2, (int)line, len, 0);
}

static int check(int start, int first, int warm, int churned)
{
    if (first - start > NTHREADS * MAX_PAGES_PER_THREAD) {
        return 30;
    }
    if (churned - warm > MAX_CHURN_GROWTH_PAGES) {
        return 60;
    }
    return 0;
}

static int run(void)
{
    int start = read_rss_pages();
    int first = 0, warm = 0, churned = 0;
    if (start < 0) {
        return 10;
    }

    for (int wave = 1; wave <= WARM_UP_WAVES + CHURN_WAVES; wave++) {
        int rc = run_wave(0x01230000u * wave, &churned);
        if (rc) {
            return 20 + rc;
        }
        if (wave == 1) {
            first = churned;
        }
        if (wave == WARM_UP_WAVES) {
            warm = churned;
        }
    }

    int rc = check(start, first, warm, churned);
    if (rc) {
        report("memory: peak pages at the start:       ", start);
        report("memory: peak pages in the first wave:  ", first);
        report("memory: peak pages after the warm-up:  ", warm);
        report("memory: peak pages after the churn:    ", churned);
    }
    return rc;
}

void _start(void)
{
    sys1(ARM_EXIT_GROUP, run());
}
