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
static unsigned long long counters[3];

/* Three-entry ARM IPv4 table exercising:
 *  - entry 0: `string` (192 B) + two `limit` matches (64 B each) + jump to entry 2;
 *  - entry 1: `connlimit` (64 B) + `limit` match (64 B) + jump to entry 2;
 *  - entry 2: underflow ACCEPT entry. */
static struct {
    char name[32];
    unsigned hooks, entries, size, hook_entry[5], underflow[5];
    unsigned count;
    void *counters;
    unsigned padding;
    /* entry 0 */
    unsigned char rule0_hdr[112];
    unsigned short str_size;
    char str_name[29];
    unsigned char str_rev;
    unsigned char str_payload[160];
    unsigned short lim0a_size;
    char lim0a_name[29];
    unsigned char lim0a_rev;
    unsigned lim0a_avg, lim0a_burst, lim0a_priv[6];
    unsigned short lim0b_size;
    char lim0b_name[29];
    unsigned char lim0b_rev;
    unsigned lim0b_avg, lim0b_burst, lim0b_priv[6];
    unsigned short target0_size;
    char target0_name[29];
    unsigned char target0_rev;
    int target0_verdict;
    unsigned target0_pad;
    /* entry 1 */
    unsigned char rule1_hdr[112];
    unsigned short cl_size;
    char cl_name[29];
    unsigned char cl_rev;
    unsigned char cl_payload[32];
    unsigned short lim1_size;
    char lim1_name[29];
    unsigned char lim1_rev;
    unsigned lim1_avg, lim1_burst, lim1_priv[6];
    unsigned short target1_size;
    char target1_name[29];
    unsigned char target1_rev;
    int target1_verdict;
    unsigned target1_pad;
    /* entry 2 */
    unsigned char rule2_hdr[112];
    unsigned short target2_size;
    char target2_name[29];
    unsigned char target2_rev;
    int target2_verdict;
    unsigned target2_pad;
} limit_table;

static int option_buf(int call, int level, int name, void *buf, unsigned len)
{
    register int r0 asm("r0") = 0x7fffffff;
    register int r1 asm("r1") = level;
    register int r2 asm("r2") = name;
    register void *r3 asm("r3") = buf;
    register unsigned r4 asm("r4") = call == ARM_GETSOCKOPT ? (unsigned)&len : len;
    register int nr asm("r7") = call;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r3), "r"(r4), "r"(nr) : "memory");
    return r0;
}

static int option(int call, int level, int name, unsigned len)
{
    return option_buf(call, level, name, &table, len);
}

static void set_u16(unsigned char *p, unsigned short v)
{
    p[0] = (unsigned char)v;
    p[1] = (unsigned char)(v >> 8);
}

static void set_str(char *dst, const char *src)
{
    while (*src) {
        *dst++ = *src++;
    }
    *dst = '\0';
}

static int probe_limit_translation(void)
{
    /* rule0: 112 + 192 (string) + 64 (limit) + 64 (limit) + 40 (target) = 472
     * rule1: 112 + 64 (connlimit) + 64 (limit) + 40 (target) = 280
     * rule2: 112 + 40 (target) = 152 */
    const unsigned rule0_target = 112 + 192 + 64 + 64;
    const unsigned rule0_next = rule0_target + 40;
    const unsigned rule1_target = 112 + 64 + 64;
    const unsigned rule1_next = rule1_target + 40;
    const unsigned rule2_off = rule0_next + rule1_next;
    const unsigned rule2_target = 112;
    const unsigned rule2_next = rule2_target + 40;
    const unsigned total = rule2_off + rule2_next;

    limit_table.hooks = 1u << 1; /* NF_INET_LOCAL_IN */
    limit_table.entries = 3;
    limit_table.size = total;
    limit_table.hook_entry[1] = 0;
    limit_table.underflow[1] = rule2_off;
    limit_table.count = 3;
    limit_table.counters = counters;
    limit_table.padding = ~0u;

    /* entry 0: string + two limits, standard-target jump across entry 1 to entry 2 */
    set_u16(limit_table.rule0_hdr + 88, (unsigned short)rule0_target);
    set_u16(limit_table.rule0_hdr + 90, (unsigned short)rule0_next);
    limit_table.str_size = 192;
    set_str(limit_table.str_name, "string");
    limit_table.str_rev = 1;
    limit_table.lim0a_size = 64;
    set_str(limit_table.lim0a_name, "limit");
    limit_table.lim0a_rev = 0;
    limit_table.lim0a_avg = 24000;
    limit_table.lim0a_burst = 100;
    limit_table.lim0b_size = 64;
    set_str(limit_table.lim0b_name, "limit");
    limit_table.lim0b_rev = 0;
    limit_table.lim0b_avg = 1000;
    limit_table.lim0b_burst = 5;
    limit_table.target0_size = 40;
    limit_table.target0_name[0] = '\0';
    limit_table.target0_verdict = (int)rule2_off;

    /* entry 1: connlimit + limit, jump to entry 2 */
    set_u16(limit_table.rule1_hdr + 88, (unsigned short)rule1_target);
    set_u16(limit_table.rule1_hdr + 90, (unsigned short)rule1_next);
    limit_table.cl_size = 64;
    set_str(limit_table.cl_name, "connlimit");
    limit_table.cl_rev = 1;
    limit_table.lim1_size = 64;
    set_str(limit_table.lim1_name, "limit");
    limit_table.lim1_rev = 0;
    limit_table.lim1_avg = 5000;
    limit_table.lim1_burst = 20;
    limit_table.target1_size = 40;
    limit_table.target1_name[0] = '\0';
    limit_table.target1_verdict = (int)rule2_off;

    /* entry 2: underflow ACCEPT */
    set_u16(limit_table.rule2_hdr + 88, (unsigned short)rule2_target);
    set_u16(limit_table.rule2_hdr + 90, (unsigned short)rule2_next);
    limit_table.target2_size = 40;
    limit_table.target2_name[0] = '\0';
    limit_table.target2_verdict = -2; /* ACCEPT */

    /* Valid ARM32 multi-limit + string + connlimit table reaches setsockopt (-EBADF). */
    if (option_buf(ARM_SETSOCKOPT, SOL_IP, IPT_SO_SET_REPLACE,
                   &limit_table, sizeof(limit_table)) != -EBADF) {
        return 30;
    }
    /* Invalid jump verdict off entry boundaries must be rejected with -EINVAL. */
    limit_table.target0_verdict = (int)rule2_off + 8;
    if (option_buf(ARM_SETSOCKOPT, SOL_IP, IPT_SO_SET_REPLACE,
                   &limit_table, sizeof(limit_table)) != -EINVAL) {
        return 31;
    }
    limit_table.target0_verdict = (int)rule2_off;
    /* Invalid underflow hook offset must be rejected with -EINVAL. */
    limit_table.underflow[1] = 8;
    if (option_buf(ARM_SETSOCKOPT, SOL_IP, IPT_SO_SET_REPLACE,
                   &limit_table, sizeof(limit_table)) != -EINVAL) {
        return 32;
    }
    limit_table.underflow[1] = rule2_off;
    /* Wrong ARM32 limit match size on second limit match must fail with -EINVAL. */
    limit_table.lim0b_size = 56;
    if (option_buf(ARM_SETSOCKOPT, SOL_IP, IPT_SO_SET_REPLACE,
                   &limit_table, sizeof(limit_table)) != -EINVAL) {
        return 33;
    }
    return 0;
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
    return probe_limit_translation();
}

void _start(void)
{
    register int result asm("r0") = run();
    register int nr asm("r7") = ARM_EXIT;
    asm volatile("svc 0" : : "r"(result), "r"(nr));
}
