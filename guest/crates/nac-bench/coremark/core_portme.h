/*
 * Porting header for EEMBC CoreMark v1.02 inside nac-bench (ARMv7 soft-float musl).
 *
 * The six upstream EEMBC benchmark files (core_main.c, core_list_join.c, core_matrix.c,
 * core_state.c, core_util.c, coremark.h) are compiled completely unmodified per the CoreMark
 * Acceptable Use Agreement. All platform glue lives here and in core_portme.c.
 */
#ifndef CORE_PORTME_H
#define CORE_PORTME_H

#include <stddef.h>
#include <stdint.h>

#define HAS_FLOAT  1
#define HAS_TIME_H 0
#define USE_CLOCK  0
#define HAS_STDIO  0
#define HAS_PRINTF 0

/* Microseconds fit in 32-bit unsigned long for >71 minutes, avoiding truncation in core_main.c. */
typedef uint32_t CORE_TICKS;

#ifndef COMPILER_VERSION
#if defined(__clang__)
#define COMPILER_VERSION "clang " __clang_version__
#elif defined(__GNUC__)
#define COMPILER_VERSION "GCC " __VERSION__
#else
#define COMPILER_VERSION "unknown"
#endif
#endif

#ifndef COMPILER_FLAGS
#ifdef FLAGS_STR
#define COMPILER_FLAGS FLAGS_STR
#else
#define COMPILER_FLAGS "-O3"
#endif
#endif

#ifndef MEM_LOCATION
#define MEM_LOCATION "Heap"
#endif

typedef signed short   ee_s16;
typedef unsigned short ee_u16;
typedef int32_t        ee_s32;
typedef float          ee_f32;
typedef unsigned char  ee_u8;
typedef uint32_t       ee_u32;
typedef uintptr_t      ee_ptr_int;
typedef size_t         ee_size_t;

#define align_mem(x) (void *)(4 + (((ee_ptr_int)(x)-1) & ~3))

#define SEED_METHOD SEED_ARG
#define MEM_METHOD  MEM_MALLOC

/* Build with up to 4 contexts; Rust sets default_num_contexts to 1 or 4 per run. */
#ifndef MULTITHREAD
#define MULTITHREAD 4
#endif
#define PARALLEL_METHOD "PThreads"

#define MAIN_HAS_NOARGC   0
#define MAIN_HAS_NORETURN 0
#define MAIN_FUNC_NAME    coremark_main

extern ee_u32 default_num_contexts;

typedef struct CORE_PORTABLE_S
{
    void *thread;
    ee_u8 created;
    ee_u8 portable_id;
} core_portable;

void portable_init(core_portable *p, int *argc, char *argv[]);
void portable_fini(core_portable *p);
int  ee_printf(const char *fmt, ...);

#endif /* CORE_PORTME_H */
