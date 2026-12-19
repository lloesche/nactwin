/* Freestanding ARM EABI. Forces repeated buffer-overflow flushes under
 * -tb-size 1 and re-enters translated code to confirm the TCG prologue
 * survives region reset. */
enum {
    ARM_MUNMAP = 91, ARM_MMAP2 = 192, ARM_EXIT_GROUP = 248,
    PROT_READ = 1, PROT_WRITE = 2, PROT_EXEC = 4,
    MAP_PRIVATE = 2, MAP_ANONYMOUS = 0x20,
    /* 8,192 distinct single-instruction TBs (~2.5-3.0 MiB of host JIT code)
     * guarantees 2+ buffer-overflow flushes in a 1 MiB translation cache. */
    FLUSH_TB_COUNT = 8192,
};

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

static int run(void)
{
    unsigned len = FLUSH_TB_COUNT * 4u;
    unsigned addr = sys6(ARM_MMAP2, 0, len, PROT_READ | PROT_WRITE | PROT_EXEC,
                         MAP_PRIVATE | MAP_ANONYMOUS, (unsigned)-1, 0);
    if (addr >= (unsigned)-4095) {
        return 1;
    }
    unsigned *insns = (unsigned *)addr;
    /* ARM encoding for `bx lr` (0xe12fff1e): each distinct PC builds its own TB. */
    for (unsigned i = 0; i < FLUSH_TB_COUNT; i++) {
        insns[i] = 0xe12fff1eu;
    }
    for (unsigned i = 0; i < FLUSH_TB_COUNT; i++) {
        ((void (*)(void))(addr + i * 4u))();
    }
    /* Re-enter translated code after flushes to confirm the TCG prologue survived. */
    ((void (*)(void))addr)();
    sys2(ARM_MUNMAP, (int)addr, (int)len);
    return 0;
}

void _start(void)
{
    sys1(ARM_EXIT_GROUP, run());
}
