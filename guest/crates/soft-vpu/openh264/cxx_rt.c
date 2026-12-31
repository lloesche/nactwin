/* Minimal C++ runtime shim for OpenH264 (compiled with -fno-exceptions -fno-rtti)
 * so libvpu.so.4 has zero dependency on libstdc++ or libc++. */

#include <pthread.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>

static pthread_mutex_t guard_lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t guard_cond = PTHREAD_COND_INITIALIZER;

static void* alloc_or_abort(unsigned int n) {
    void* p = malloc(n ? n : 1);
    if (!p) abort();
    return p;
}

void* _Znwj(unsigned int n) { return alloc_or_abort(n); }
void* _Znaj(unsigned int n) { return alloc_or_abort(n); }
void _ZdlPv(void* p) { free(p); }
void _ZdlPvj(void* p, unsigned int n) { (void)n; free(p); }
void _ZdaPv(void* p) { free(p); }
void _ZdaPvj(void* p, unsigned int n) { (void)n; free(p); }
void __cxa_pure_virtual(void) { abort(); }

/* ARM C++ ABI uses a 32-bit guard object: bit 0 = initialized, bit 1 = in progress.
 * Releasing guard_lock while the initializer runs prevents deadlocks on nested statics. */
int __cxa_guard_acquire(uint32_t* guard) {
    if (__atomic_load_n(guard, __ATOMIC_ACQUIRE) & 1u) {
        return 0;
    }
    pthread_mutex_lock(&guard_lock);
    while ((*guard & 3u) == 2u) {
        pthread_cond_wait(&guard_cond, &guard_lock);
    }
    if (*guard & 1u) {
        pthread_mutex_unlock(&guard_lock);
        return 0;
    }
    __atomic_store_n(guard, 2u, __ATOMIC_RELAXED);
    pthread_mutex_unlock(&guard_lock);
    return 1;
}

void __cxa_guard_release(uint32_t* guard) {
    pthread_mutex_lock(&guard_lock);
    __atomic_store_n(guard, 1u, __ATOMIC_RELEASE);
    pthread_cond_broadcast(&guard_cond);
    pthread_mutex_unlock(&guard_lock);
}
