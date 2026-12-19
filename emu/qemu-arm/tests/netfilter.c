/* Freestanding ARM EABI. A positive invalid fd gets past QEMU's initial
 * check. EBADF then proves dispatch without changing any firewall rules. */
enum {
    ARM_EXIT = 1, ARM_SETSOCKOPT = 294, ARM_GETSOCKOPT = 295,
    IPT_SO_SET_REPLACE = 64, IPT_SO_SET_ADD_COUNTERS = 65,
    IPT_SO_GET_INFO = 64, IPT_SO_GET_ENTRIES = 65,
    IPT_SO_GET_REVISION_MATCH = 66, IPT_SO_GET_REVISION_TARGET = 67,
    EBADF = 9, EFAULT = 14, EINVAL = 22,
};

/* ARM ipt_replace. No entries are needed to check the counters mapping. */
static struct {
    char name[32];
    unsigned hooks, entries, size, hook_entry[5], underflow[5];
    unsigned count;
    void *counters;
    unsigned padding;
} table;
static unsigned long long counters[2];

static int option(int call, int name, unsigned len)
{
    register int r0 asm("r0") = 0x7fffffff;
    register int r1 asm("r1") = 0; /* SOL_IP */
    register int r2 asm("r2") = name;
    register void *r3 asm("r3") = &table;
    register unsigned r4 asm("r4") = call == ARM_GETSOCKOPT ? (unsigned)&len : len;
    register int nr asm("r7") = call;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r3), "r"(r4), "r"(nr) : "memory");
    return r0;
}

static int run(void)
{
    if (option(ARM_GETSOCKOPT, IPT_SO_GET_INFO, 84) != -EBADF ||
        option(ARM_GETSOCKOPT, IPT_SO_GET_ENTRIES, 40) != -EBADF ||
        option(ARM_GETSOCKOPT, IPT_SO_GET_REVISION_MATCH, 30) != -EBADF ||
        option(ARM_GETSOCKOPT, IPT_SO_GET_REVISION_TARGET, 30) != -EBADF ||
        option(ARM_SETSOCKOPT, IPT_SO_SET_ADD_COUNTERS, 40) != -EBADF) {
        return 1;
    }
    if (option(ARM_GETSOCKOPT, IPT_SO_GET_INFO, 83) != -EINVAL ||
        option(ARM_GETSOCKOPT, IPT_SO_GET_ENTRIES, 39) != -EINVAL ||
        option(ARM_GETSOCKOPT, IPT_SO_GET_REVISION_MATCH, 29) != -EINVAL ||
        option(ARM_GETSOCKOPT, IPT_SO_GET_REVISION_TARGET, 31) != -EINVAL ||
        option(ARM_SETSOCKOPT, IPT_SO_SET_ADD_COUNTERS, ~0u) != -EINVAL ||
        option(ARM_SETSOCKOPT, IPT_SO_SET_REPLACE, 95) != -EINVAL) {
        return 2;
    }
    table.count = 1;
    table.counters = counters;
    table.padding = ~0u;
    if (option(ARM_SETSOCKOPT, IPT_SO_SET_REPLACE, sizeof(table)) != -EBADF ||
        table.counters != counters || table.padding != ~0u) {
        return 3;
    }
    table.counters = (void *)~0u;
    if (option(ARM_SETSOCKOPT, IPT_SO_SET_REPLACE, sizeof(table)) != -EFAULT) {
        return 4;
    }
    table.count = ~0u;
    if (option(ARM_SETSOCKOPT, IPT_SO_SET_REPLACE, sizeof(table)) != -EINVAL) {
        return 5;
    }
    return 0;
}

void _start(void)
{
    register int result asm("r0") = run();
    register int nr asm("r7") = ARM_EXIT;
    asm volatile("svc 0" : : "r"(result), "r"(nr));
}
