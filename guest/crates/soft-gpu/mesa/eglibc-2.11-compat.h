/*
 * Included before every source file of the Mesa build (see build.sh).
 *
 * Zig compiles against the C library of the chosen glibc version (2.11), but its headers are
 * those of a current glibc: with _GNU_SOURCE they also declare functions and types that 2.11
 * lacks. Mesa brings fallbacks for exactly those when its configure checks don't find them
 * (they don't link against 2.11), and its fallbacks then collide with the headers'
 * declarations. The headers are read here first, keeping their declarations; the defines below
 * then rename Mesa's fallbacks, which no longer collide and are what Mesa's code calls.
 *
 * _GNU_SOURCE is forced so the headers are read once, with the feature set Mesa builds with
 * anyway (its build defines it too).
 */
#ifndef SOFT_GPU_EGLIBC_2_11_COMPAT_H
#define SOFT_GPU_EGLIBC_2_11_COMPAT_H

#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#include <stdlib.h>

/* C11 call_once (glibc 2.28): Mesa's c11/threads.h implements it on pthreads. */
#define once_flag mesa_once_flag
#define call_once mesa_call_once

/* secure_getenv (glibc 2.17): Mesa's util/u_debug.h falls back to getenv. */
#define secure_getenv mesa_secure_getenv

/*
 * pthread_setname_np (glibc 2.12): Mesa names only its own threads, which prctl has always
 * done. Unlike pthread_setname_np, which refuses names over 15 characters, prctl cuts them.
 */
#include <errno.h>
#include <pthread.h>
#include <sys/prctl.h>

static inline int soft_gpu_setname_np(pthread_t thread, const char *name)
{
   if (!pthread_equal(thread, pthread_self()))
      return ENOSYS;
   return prctl(PR_SET_NAME, (unsigned long)name, 0, 0, 0) == 0 ? 0 : errno;
}
#define pthread_setname_np soft_gpu_setname_np

#endif
