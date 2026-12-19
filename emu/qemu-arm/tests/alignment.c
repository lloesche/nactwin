/* ARM EABI. The navigation library reads words two bytes off a word boundary. */
enum { ARM_EXIT = 1, ARM_FORK = 2, ARM_WAIT4 = 114, ARM_SIGBUS = 7 };

static int exclusive_access_faults(const unsigned char *address)
{
    register int pid asm("r0");
    register int nr asm("r7") = ARM_FORK;
    asm volatile("svc 0" : "=r"(pid) : "r"(nr) : "memory");
    if (pid < 0) {
        return 3;
    }
    if (!pid) {
        /* Only ordinary transfers get the kernel's alignment fixup. */
        asm volatile("ldrex r0, [%0]" : : "r"(address) : "r0", "memory");
        return 4;
    }

    int status = 0;
    register int *out asm("r1") = &status;
    register int options asm("r2") = 0;
    register int usage asm("r3") = 0;
    nr = ARM_WAIT4;
    asm volatile("svc 0" : "+r"(pid) : "r"(out), "r"(options), "r"(usage), "r"(nr) : "memory");
    /* The low seven bits hold the terminating signal, excluding the core flag. */
    return pid > 0 && (status & 127) == ARM_SIGBUS ? 0 : 5;
}

static int run(void)
{
    static const unsigned char message[20] __attribute__((aligned(4))) = {
        0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16
    };
    unsigned char copy[20] __attribute__((aligned(4))) = {0};
    const unsigned char *src = message + 2;
    unsigned char *dst = copy + 2;

    asm volatile("ldmia %0!, {r0-r3}\n\t"
                 "stmia %1!, {r0-r3}"
                 : "+&r"(src), "+r"(dst) : : "r0", "r1", "r2", "r3", "memory");

    if (src != message + 18 || dst != copy + 18) {
        return 1;
    }
    for (unsigned i = 0; i < sizeof(copy); i++) {
        if (copy[i] != message[i]) {
            return 2;
        }
    }
    return exclusive_access_faults(message + 2);
}

void _start(void)
{
    register int result asm("r0") = run();
    register int nr asm("r7") = ARM_EXIT;
    asm volatile("svc 0" : : "r"(result), "r"(nr));
}
