/* Freestanding ARM EABI. A positive invalid fd gets past QEMU's initial
 * check. EBADF then proves dispatch without changing any firewall rules. */
enum {
    ARM_EXIT = 1, ARM_SETSOCKOPT = 294, ARM_GETSOCKOPT = 295,
    SOL_IP = 0, SOL_IPV6 = 41,
    IPT_SO_SET_REPLACE = 64, IPT_SO_SET_ADD_COUNTERS = 65,
    IPT_SO_GET_INFO = 64, IPT_SO_GET_ENTRIES = 65,
    IPT_SO_GET_REVISION_MATCH = 66, IPT_SO_GET_REVISION_TARGET = 67,
    IP6T_SO_GET_REVISION_MATCH = 68, IP6T_SO_GET_REVISION_TARGET = 69,
    EBADF = 9, EFAULT = 14, EINVAL = 22, ENOPROTOOPT = 92,
};

/* ARM ipt_replace / ip6t_replace header. No entries are needed to check the
 * counters mapping. */
static struct {
    char name[32];
    unsigned hooks, entries, size, hook_entry[5], underflow[5];
    unsigned count;
    void *counters;
    unsigned padding;
} table;
static unsigned long long counters[2];

static int option(int call, int level, int name, unsigned len)
{
    register int r0 asm("r0") = 0x7fffffff;
    register int r1 asm("r1") = level;
    register int r2 asm("r2") = name;
    register void *r3 asm("r3") = &table;
    register unsigned r4 asm("r4") = call == ARM_GETSOCKOPT ? (unsigned)&len : len;
    register int nr asm("r7") = call;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r3), "r"(r4), "r"(nr) : "memory");
    return r0;
}

static int probe_family(int level, int rev_match, int rev_target)
{
    if (option(ARM_GETSOCKOPT, level, IPT_SO_GET_INFO, 84) != -EBADF ||
        option(ARM_GETSOCKOPT, level, IPT_SO_GET_ENTRIES, 40) != -EBADF ||
        option(ARM_GETSOCKOPT, level, rev_match, 30) != -EBADF ||
        option(ARM_GETSOCKOPT, level, rev_target, 30) != -EBADF ||
        option(ARM_SETSOCKOPT, level, IPT_SO_SET_ADD_COUNTERS, 40) != -EBADF) {
        return 1;
    }
    if (option(ARM_GETSOCKOPT, level, IPT_SO_GET_INFO, 83) != -EINVAL ||
        option(ARM_GETSOCKOPT, level, IPT_SO_GET_ENTRIES, 39) != -EINVAL ||
        option(ARM_GETSOCKOPT, level, rev_match, 29) != -EINVAL ||
        option(ARM_GETSOCKOPT, level, rev_target, 31) != -EINVAL ||
        option(ARM_SETSOCKOPT, level, IPT_SO_SET_ADD_COUNTERS, ~0u) != -EINVAL ||
        option(ARM_SETSOCKOPT, level, IPT_SO_SET_REPLACE, 95) != -EINVAL) {
        return 2;
    }
    table.count = 1;
    table.counters = counters;
    table.padding = ~0u;
    if (option(ARM_SETSOCKOPT, level, IPT_SO_SET_REPLACE, sizeof(table)) != -EBADF ||
        table.counters != counters || table.padding != ~0u) {
        return 3;
    }
    table.counters = (void *)~0u;
    if (option(ARM_SETSOCKOPT, level, IPT_SO_SET_REPLACE, sizeof(table)) != -EFAULT) {
        return 4;
    }
    table.count = ~0u;
    if (option(ARM_SETSOCKOPT, level, IPT_SO_SET_REPLACE, sizeof(table)) != -EINVAL) {
        return 5;
    }
    return 0;
}

static int run(void)
{
    int rc = probe_family(SOL_IP, IPT_SO_GET_REVISION_MATCH, IPT_SO_GET_REVISION_TARGET);
    if (rc) {
        return rc;
    }
    rc = probe_family(SOL_IPV6, IP6T_SO_GET_REVISION_MATCH, IP6T_SO_GET_REVISION_TARGET);
    if (rc) {
        return 10 + rc;
    }
    /* IPv6 revision optnames (68/69) must not be accepted under SOL_IP. */
    if (option(ARM_GETSOCKOPT, SOL_IP, IP6T_SO_GET_REVISION_MATCH, 30) != -ENOPROTOOPT ||
        option(ARM_GETSOCKOPT, SOL_IP, IP6T_SO_GET_REVISION_TARGET, 30) != -ENOPROTOOPT) {
        return 20;
    }
    return 0;
}

void _start(void)
{
    register int result asm("r0") = run();
    register int nr asm("r7") = ARM_EXIT;
    asm volatile("svc 0" : : "r"(result), "r"(nr));
}
