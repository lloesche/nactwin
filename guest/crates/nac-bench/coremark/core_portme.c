/*
 * Porting implementation for EEMBC CoreMark v1.02 inside nac-bench (ARMv7 soft-float musl).
 *
 * Uses musl's malloc/free, pthread_create/pthread_join and vsnprintf directly from Rust's
 * self-contained musl libc.a, requiring only two Rust shims: monotonic microsecond time and output
 * line capture. Compiled with -ffreestanding so no cross C sysroot headers are required.
 */
#include <stdarg.h>
#include <stddef.h>
#include <stdint.h>

#include "coremark.h"

/* Resolved from Rust's self-contained musl libc.a (musl's pthread_t is `struct __pthread *`). */
extern void *malloc(size_t size);
extern void  free(void *ptr);
extern int   vsnprintf(char *buf, size_t size, const char *fmt, va_list ap);
extern int   pthread_create(void **thread, const void *attr, void *(*start)(void *), void *arg);
extern int   pthread_join(void *thread, void **retval);

/* Thin Rust shims in nac-bench/src/coremark.rs. */
extern uint64_t nac_coremark_now_us(void);
extern void     nac_coremark_emit(const char *ptr, size_t len);

ee_u32 default_num_contexts = 1;

static uint64_t start_us = 0;
static uint64_t stop_us  = 0;

void *
portable_malloc(ee_size_t size)
{
    return malloc(size);
}

void
portable_free(void *p)
{
    free(p);
}

void
start_time(void)
{
    start_us = nac_coremark_now_us();
}

void
stop_time(void)
{
    stop_us = nac_coremark_now_us();
}

CORE_TICKS
get_time(void)
{
    uint64_t diff = (stop_us >= start_us) ? (stop_us - start_us) : 0;
    if (diff > UINT32_MAX)
        return UINT32_MAX;
    return (CORE_TICKS)diff;
}

secs_ret
time_in_secs(CORE_TICKS ticks)
{
    return ((secs_ret)ticks) / 1000000.0;
}

void
portable_init(core_portable *p, int *argc, char *argv[])
{
    (void)argc;
    (void)argv;
    p->thread      = NULL;
    p->created     = 0;
    p->portable_id = 1;
}

void
portable_fini(core_portable *p)
{
    p->portable_id = 0;
}

ee_u8
core_start_parallel(core_results *res)
{
    res->port.thread  = NULL;
    res->port.created = 0;
    if (default_num_contexts <= 1)
    {
        iterate(res);
        return 0;
    }
    if (pthread_create(&res->port.thread, NULL, iterate, res) != 0)
    {
        /* Zero CRCs so unmodified core_main.c never reads uninitialized stack memory, and emit an
         * ERROR! line because core_main.c ignores core_start_parallel's return value and resets
         * res->err before checking CRCs. */
        res->crc       = 0;
        res->crclist   = 0;
        res->crcmatrix = 0;
        res->crcstate  = 0;
        res->err++;
        ee_printf("ERROR! pthread_create failed\n");
        return 1;
    }
    res->port.created = 1;
    return 0;
}

ee_u8
core_stop_parallel(core_results *res)
{
    if (!res->port.created)
        return 0;
    res->port.created = 0;
    if (pthread_join(res->port.thread, NULL) != 0)
    {
        res->err++;
        ee_printf("ERROR! pthread_join failed\n");
        return 1;
    }
    return 0;
}

int
ee_printf(const char *fmt, ...)
{
    char    buf[512];
    va_list ap;
    int     n;
    size_t  len;

    va_start(ap, fmt);
    n = vsnprintf(buf, sizeof(buf), fmt, ap);
    va_end(ap);
    if (n <= 0)
        return n;
    len = ((size_t)n < sizeof(buf)) ? (size_t)n : (sizeof(buf) - 1);
    nac_coremark_emit(buf, len);
    return n;
}
