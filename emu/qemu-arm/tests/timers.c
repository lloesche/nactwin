/* Freestanding ARM EABI. A process can have many more POSIX timers than QEMU's own table of 32
 * holds: each gets an ID of its own, expires with its own value and can be deleted. QEMU takes the
 * first free slot of its table, so timers created after that get the same IDs again. */
enum {
    ARM_WRITE = 4, ARM_RT_SIGPROCMASK = 175, ARM_RT_SIGTIMEDWAIT = 177, ARM_EXIT_GROUP = 248,
    ARM_TIMER_CREATE = 257, ARM_TIMER_SETTIME = 258, ARM_TIMER_DELETE = 261,
    CLOCK_MONOTONIC = 1, SIG_BLOCK = 0, SIGUSR1 = 10, SIGEV_SIGNAL = 0,
    MASK_SIZE = 8, NTIMERS = 200,
};

struct sigevent {
    int value, signo, notify, pad[13];
};
struct timespec {
    int seconds, nanoseconds;
};
struct itimerspec {
    struct timespec interval, first;
};
struct siginfo {
    int signo, error, code, timer, overrun, value, pad[26];
};

static int timers[NTIMERS];
static struct sigevent events[NTIMERS];

static int sys4(int nr, int a, int b, int c, int d)
{
    register int r0 asm("r0") = a, r1 asm("r1") = b, r2 asm("r2") = c;
    register int r3 asm("r3") = d;
    register int r7 asm("r7") = nr;
    asm volatile("svc 0" : "+r"(r0) : "r"(r1), "r"(r2), "r"(r3), "r"(r7) : "memory");
    return r0;
}

/* Creates the timers, lets each expire and deletes them. */
static int run(const unsigned *mask, int again)
{
    static const struct itimerspec soon = { .first = { 0, 1000 * 1000 } };
    static const struct timespec patience = { 5, 0 };

    for (int i = 0; i < NTIMERS; i++) {
        int before = timers[i];
        events[i].value = 1000 + i;
        events[i].signo = SIGUSR1;
        events[i].notify = SIGEV_SIGNAL;
        if (sys4(ARM_TIMER_CREATE, CLOCK_MONOTONIC, (int)&events[i], (int)&timers[i], 0)) {
            return 11;
        }
        if (again && timers[i] != before) {
            return 17;
        }
        for (int j = 0; j < i; j++) {
            if (timers[j] == timers[i]) {
                return 12;
            }
        }
    }
    for (int i = 0; i < NTIMERS; i++) {
        struct siginfo info;
        if (sys4(ARM_TIMER_SETTIME, timers[i], 0, (int)&soon, 0)) {
            return 13;
        }
        if (sys4(ARM_RT_SIGTIMEDWAIT, (int)mask, (int)&info, (int)&patience, MASK_SIZE)
            != SIGUSR1) {
            return 14;
        }
        if (info.value != 1000 + i) {
            return 15;
        }
    }
    for (int i = 0; i < NTIMERS; i++) {
        if (sys4(ARM_TIMER_DELETE, timers[i], 0, 0, 0)) {
            return 16;
        }
    }
    return 0;
}

void _start(void)
{
    static const char passed[] = "timers: all expired\n";
    static const unsigned mask[2] = { 1u << (SIGUSR1 - 1), 0 };
    int code = sys4(ARM_RT_SIGPROCMASK, SIG_BLOCK, (int)mask, 0, MASK_SIZE) ? 10 : 0;
    for (int round = 0; !code && round < 2; round++) {
        code = run(mask, round);
    }
    if (!code) {
        sys4(ARM_WRITE, 1, (int)passed, sizeof(passed) - 1, 0);
    }
    sys4(ARM_EXIT_GROUP, code, 0, 0, 0);
    __builtin_unreachable();
}
