/* ARM EABI calls and Linux UAPI constants, no guest sysroot required. */
enum {
    ARM_EXIT = 1, ARM_FANOTIFY_INIT = 367, ARM_FANOTIFY_MARK = 368,
    EPERM = 1, EBADF = 9, EFAULT = 14, EINVAL = 22,
    FAN_CLOEXEC = 1, FAN_NONBLOCK = 2, FAN_REPORT_FID = 0x200,
    FAN_MARK_ADD = 1, FAN_MARK_FLUSH = 0x80, FAN_OPEN = 0x20,
};

static int invoke(int nr, int a, int b, unsigned long long mask, int dirfd, const char *path)
{
    register int r0 asm("r0") = a;
    register int r1 asm("r1") = b;
    register int r2 asm("r2") = mask;
    register int r3 asm("r3") = mask >> 32;
    register int r4 asm("r4") = dirfd;
    register const char *r5 asm("r5") = path;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0)
                 : "r"(r1), "r"(r2), "r"(r3), "r"(r4), "r"(r5), "r"(r7)
                 : "memory");
    return r0;
}

static int run(void)
{
    int fd = invoke(ARM_FANOTIFY_INIT, FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_FID,
                    0, 0, 0, 0);
    /* Some hosts restrict unprivileged groups. Still check pathname
     * validation and dispatch on an invalid descriptor. */
    if (fd < 0 && fd != -EPERM) {
        return 1;
    }
    if (invoke(ARM_FANOTIFY_MARK, -1, FAN_MARK_ADD, FAN_OPEN, -100, ".") != -EBADF) {
        return 2;
    }
    if (invoke(ARM_FANOTIFY_MARK, -1, FAN_MARK_ADD, FAN_OPEN, -100, (void *)1) != -EFAULT) {
        return 3;
    }
    if (fd >= 0) {
        if (invoke(ARM_FANOTIFY_MARK, fd, FAN_MARK_FLUSH, 0, -100, 0)) {
            return 4;
        }
        if (invoke(ARM_FANOTIFY_MARK, fd, FAN_MARK_ADD,
                   (1ULL << 48) | FAN_OPEN, -100, ".") != -EINVAL) {
            return 5;
        }
    }
    return 0;
}

void _start(void)
{
    invoke(ARM_EXIT, run(), 0, 0, 0, 0);
}
