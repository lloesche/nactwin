/* Freestanding ARM EABI. What the firmware's CarPlay library asks of Linux for its mDNS sockets and
 * its ring buffers: the interface of an IPv6 socket's multicasts, and memory mapped twice; and that
 * code in remapped memory isn't run as it was translated before. */
enum {
    ARM_EXIT = 1, ARM_WRITE = 4, ARM_MMAP2 = 192, ARM_REMAP_FILE_PAGES = 253, ARM_SOCKET = 281,
    ARM_SETSOCKOPT = 294, ARM_GETSOCKOPT = 295,
    AF_INET6 = 10, SOCK_DGRAM = 2, SOL_IPV6 = 41, IPV6_MULTICAST_IF = 17,
    LOOPBACK = 1, NO_INTERFACE = 0x7fffffff,
    PROT_READ_WRITE = 3, PROT_ALL = 7, MAP_SHARED = 1, MAP_PRIVATE = 2, MAP_ANONYMOUS = 0x20,
    HALF = 4 * 4096,
    ENODEV = 19, EINVAL = 22,
};

static int sys6(int nr, int a, int b, int c, int d, int e, int f)
{
    register int r0 asm("r0") = a, r1 asm("r1") = b, r2 asm("r2") = c;
    register int r3 asm("r3") = d, r4 asm("r4") = e, r5 asm("r5") = f;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r3), "r"(r4), "r"(r5), "r"(r7)
                 : "memory");
    return r0;
}

static int multicast_interface(void)
{
    int interface = LOOPBACK, size = sizeof(interface);
    int fd = sys6(ARM_SOCKET, AF_INET6, SOCK_DGRAM, 0, 0, 0, 0);

    if (fd < 0) {
        return 10;
    }
    if (sys6(ARM_SETSOCKOPT, fd, SOL_IPV6, IPV6_MULTICAST_IF, (int)&interface, size, 0)) {
        return 11;
    }
    interface = 0;
    if (sys6(ARM_GETSOCKOPT, fd, SOL_IPV6, IPV6_MULTICAST_IF, (int)&interface, (int)&size, 0)
        || interface != LOOPBACK) {
        return 12;
    }
    interface = NO_INTERFACE;
    if (sys6(ARM_SETSOCKOPT, fd, SOL_IPV6, IPV6_MULTICAST_IF, (int)&interface, size, 0)
        != -ENODEV) {
        return 13;
    }
    return 0;
}

static int map(int flags)
{
    return sys6(ARM_MMAP2, 0, 2 * HALF, PROT_READ_WRITE, flags | MAP_ANONYMOUS, -1, 0);
}

static int remap_second_half(int address)
{
    return sys6(ARM_REMAP_FILE_PAGES, address + HALF, HALF, 0, 0, 0, 0);
}

static int mirrored_memory(void)
{
    int address = map(MAP_SHARED), unshared = map(MAP_PRIVATE);
    volatile char *ring = (volatile char *)address;

    if ((unsigned)address > -4096u || (unsigned)unshared > -4096u) {
        return 20;
    }
    if (remap_second_half(address)) {
        return 21;
    }
    for (int i = 0; i < HALF; i += 1021) {
        ring[i] = 1 + i % 100;
        if (ring[i + HALF] != 1 + i % 100) {
            return 22;
        }
        ring[i + HALF] = 101;
        if (ring[i] != 101) {
            return 23;
        }
    }
    return remap_second_half(unshared) == -EINVAL ? 0 : 24;
}

static int remapped_code(void)
{
    enum { PAGE = 4096, RETURN_0 = (int)0xe3a00000, RETURN = (int)0xe12fff1e };
    int address = sys6(ARM_MMAP2, 0, 2 * PAGE, PROT_ALL, MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    volatile int *pages = (volatile int *)address;

    if ((unsigned)address > -4096u) {
        return 30;
    }
    for (int page = 0; page < 2; page++) {
        /* mov r0, #1 or #2; bx lr */
        pages[page * PAGE / 4] = RETURN_0 | (page + 1);
        pages[page * PAGE / 4 + 1] = RETURN;
    }
    if (((int (*)(void))address)() != 1) {
        return 31;
    }
    if (sys6(ARM_REMAP_FILE_PAGES, address, PAGE, 0, 1, 0, 0)) {
        return 32;
    }
    return ((int (*)(void))address)() == 2 ? 0 : 33;
}

void _start(void)
{
    static const char passed[] = "carplay: multicast interface and mirrored memory\n";
    int code = multicast_interface();

    if (!code) {
        code = mirrored_memory();
    }
    if (!code) {
        code = remapped_code();
    }
    if (!code) {
        sys6(ARM_WRITE, 1, (int)passed, sizeof(passed) - 1, 0, 0, 0);
    }
    sys6(ARM_EXIT, code, 0, 0, 0, 0, 0);
    __builtin_unreachable();
}
