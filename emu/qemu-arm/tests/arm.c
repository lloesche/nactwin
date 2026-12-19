/* Freestanding ARM EABI probe. No guest C library or actual devices needed.
 * With fd -1, EBADF identifies a command which reached the host kernel;
 * unknown requests must instead be rejected by QEMU with ENOTTY.
 */
/* Linux ARM EABI syscall numbers and asm-generic errno values. Keep the
 * probe independent of a guest sysroot or a second kernel build. */
enum { ARM_EXIT = 1, ARM_IOCTL = 54, EBADF = 9, EFAULT = 14, EINVAL = 22, ENOTTY = 25 };

static int request(unsigned cmd, void *arg)
{
    register int r0 asm("r0") = -1;
    register unsigned r1 asm("r1") = cmd;
    register void *r2 asm("r2") = arg;
    register int nr asm("r7") = ARM_IOCTL;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(nr) : "memory");
    return r0;
}

static unsigned record[1024] __attribute__((aligned(8)));

static int run(void)
{
    static const unsigned commands[] = {
        /* PCM, timer and control, failures 1..20. */
        0x00004112, 0x00004140, 0x00004142, 0x00004143, 0x40044103,
        0x40045402, 0x40045532, 0x80044100, 0x80044121, 0x80045500,
        0x80045530, 0x80104132, 0x806c4120, 0x81204101, 0x81785501,
        0xc0684113, 0xc0844123, 0xc1205531, 0xc25c4110, 0xc25c4111,
        /* Input and uinput, failures 21..39. */
        0x00005501, 0x40045564, 0x40045565, 0x40045567, 0x4004556e,
        0x401c5504, 0x405c5503, 0x80084523, 0x80184540, 0x80184541,
        0x80184558, 0x8018456f, 0x80184575, 0x80184576, 0x80184579,
        0x80204520, 0x80614521, 0x8084450a, 0x81004506,
        /* Flash and UBI, failures 40..48. */
        0x00004d13, 0x40084d02, 0x40084d0b, 0x40084f00, 0x40186f40,
        0x40986f00, 0x80104d12, 0x80204d01, 0xc0184d16,
        /* Graphics, failures 49..58. */
        0x00004602, 0x00004611, 0x40086409, 0xc0086448, 0xc010640c,
        0xc0106441, 0xc010644b, 0xc0186449, 0xc0386444, 0xc0406442,
        /* Watchdog, failures 59..62. */
        0x80045704, 0x80045705, 0x80285700, 0xc0045706,
        /* Autofs, failures 63..69. */
        0xc0189371, 0xc0189372, 0xc0189373, 0xc0189374, 0xc0189376,
        0xc0189377, 0xc018937a,
        /* Cryptodev, failures 70..74. */
        0x40046367, 0x8004636a, 0xc01c6366, 0xc01c6368, 0xc10c636b,
        /* Miscellaneous services, failures 75..79. */
        0x00005331, 0x00005437, 0x00008923, 0x00008983, 0x40085203,
        /* Watchdog and shared memory, failures 80..83. */
        0x80045701, 0x80045702, 0x80045707, 0x5f01,
    };

    void *buf = record;
    for (unsigned i = 0; i < sizeof(commands) / sizeof(*commands); i++) {
        /* Only autofs needs a nonzero header size. */
        record[2] = (commands[i] & 0xff00) == 0x9300 ? 24 : 0;
        if (request(commands[i], buf) != -EBADF) {
            return i + 1;
        }
    }
    /* ARM iw_point packs length and flags just after its 32-bit pointer. */
    record[4] = (unsigned)&record[32];
    record[5] = 4;
    if (request(0x8b1b, buf) != -EBADF || request(0x8b06, buf) != -EBADF) {
        return 104;
    }
    record[4] = -2;
    if (request(0x8b19, buf) != -EFAULT) {
        return 105;
    }
    record[4] = record[5] = 0;
    /* Different event family, lengths and axis from the observed calls. */
    if (request(0x80044522, buf) != -EBADF || request(0x80404506, buf) != -EBADF ||
        request(0x8024450a, buf) != -EBADF || request(0x8018457f, buf) != -EBADF) {
        return 102;
    }
    if (request(0x8003450a, buf) != -EINVAL || request(0x80184580, buf) != -ENOTTY ||
        request(0x40184506, buf) != -ENOTTY || request(0x80044540, buf) != -ENOTTY) {
        return 103;
    }
    record[0] = (unsigned)&record[32];
    record[1] = 1;
    if (request(0x707, buf) != -EBADF) {
        return 110;
    }
    record[2] = (unsigned)&record[32];
    if (request(0xc00c4d03, buf) != -EBADF ||
        request(0xc00c4d04, buf) != -EBADF) {
        return 111;
    }
    record[3] = 0;
    if (request(0xc0106443, buf) != -EBADF) {
        return 112;
    }
    record[4] = record[2];
    record[32] = 10; /* ETHTOOL_GLINK */
    if (request(0x8946, buf) != -EBADF) {
        return 113;
    }
    if (request(0xc0854123, buf) != -ENOTTY || request(0xffffffff, buf) != -ENOTTY) {
        return 100;
    }
    if (request(0xc0844123, (void *)-8) != -EFAULT ||
        request(0xc25c4110, 0) != -EFAULT) {
        return 101;
    }
    return 0;
}

void _start(void)
{
    register int result asm("r0") = run();
    register int nr asm("r7") = ARM_EXIT;
    asm volatile("svc 0" : : "r"(result), "r"(nr));
}
