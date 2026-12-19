/* Exercise the patched converters against a native LP64 device double.
 * Only one page at guest address 0x1000 exists in this fixture.
 */
#include <assert.h>
#include <errno.h>
#include <stdlib.h>
#include <mtd/ubi-user.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <net/if.h>
#include <linux/random.h>
#include <linux/limits.h>
#include <linux/ethtool.h>
#include <linux/sockios.h>
#include <linux/auto_dev-ioctl.h>
#include <sys/sysmacros.h>
#include <linux/uinput.h>
#include <stdio.h>
#include <unistd.h>
#include <linux/i2c.h>
#include <linux/i2c-dev.h>
#include <libdrm/virtgpu_drm.h>
#include <mtd/mtd-user.h>
#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include <time.h>
#include <sys/ioctl.h>
#include <linux/fb.h>
#include <sound/asound.h>

typedef int32_t abi_long;
typedef uint32_t abi_ulong;
#define VERIFY_READ 0
#define VERIFY_WRITE 1
#define TARGET_EINVAL EINVAL
#define TARGET_EOPNOTSUPP EOPNOTSUPP
#define g2h_untagged(addr) (page + ((addr) - 4096))
#define TARGET_EFAULT EFAULT
#define TARGET_ENOTTY ENOTTY
#define TARGET_EOVERFLOW EOVERFLOW
#define QEMU_BUILD_BUG_ON(x) _Static_assert(!(x), #x)
#define get_errno(x) (x)
#define thread_cpu NULL
#define safe_ioctl(fd, cmd, arg) device((cmd), (void *)(uintptr_t)(arg))

static unsigned char page[4096];
static unsigned char shadow[4096];
static bool read_only;
static bool copy_mapping;
static int unsupported;
#define qemu_log_mask(...) (unsupported++)
static bool access_ok(void *cpu, int type, abi_ulong addr, size_t size)
{
    return !(type == VERIFY_WRITE && read_only) && addr >= 4096 &&
           addr <= 8192 && size <= 8192 - addr;
}

static void *lock_user(int type, abi_ulong addr, size_t size, bool copy)
{
    if (!access_ok(NULL, type, addr, size)) {
        return NULL;
    }
    if (!copy_mapping) {
        return page + (addr - 4096);
    }
    memcpy(shadow, page + (addr - 4096), size);
    return shadow;
}

static void unlock_user(void *p, abi_ulong addr, size_t size)
{
    if (size && copy_mapping) {
        assert(access_ok(NULL, VERIFY_WRITE, addr, size));
        memcpy(page + (addr - 4096), p, size);
    }
}

static int copy_from_user(void *out, abi_ulong addr, size_t size)
{
    if (!access_ok(NULL, VERIFY_READ, addr, size)) {
        return -EFAULT;
    }
    memcpy(out, page + (addr - 4096), size);
    return 0;
}

static int copy_to_user(abi_ulong addr, const void *in, size_t size)
{
    assert(access_ok(NULL, VERIFY_WRITE, addr, size));
    memcpy(page + (addr - 4096), in, size);
    return 0;
}

static const char *path;
static ssize_t test_link(const char *link, char *out, size_t size)
{
    assert(path && strlen(path) < size);
    memcpy(out, path, strlen(path));
    return strlen(path);
}
#define readlink test_link

#define QEMU_PACKED __attribute__((packed))
#define ARRAY_SIZE(x) (sizeof(x) / sizeof((x)[0]))
#define MIN(a, b) ((a) < (b) ? (a) : (b))
/* Single-threaded stand-ins for QEMU's lock and allocator. Exercise
 * the real registry, including dup, replacement and close. */
typedef int QemuMutex;
#define qemu_mutex_init(m) ((void)0)
#define qemu_mutex_lock(m) ((void)0)
#define qemu_mutex_unlock(m) ((void)0)
#define QEMU_LOCK_GUARD(m) ((void)0)
#define g_renew(type, mem, n) realloc(mem, sizeof(type) * (n))
#define g_free free
#define g_new0(type, n) calloc(n, sizeof(type))
#include "fd-trans.h"
TargetFdTrans **target_fd_trans;
QemuMutex target_fd_trans_lock;
unsigned int target_fd_max;

static int test_stat(int fd, struct stat *st)
{
    st->st_mode = S_IFCHR;
    st->st_rdev = fd == 9 ? makedev(13, 65) : makedev(116, 1);
    return 0;
}
#define fstat test_stat

static int safe_read(int fd, void *p, size_t size)
{
    if (fd == 1) {
        struct input_event *e = p;
        assert(size == 2 * sizeof(*e));
        *e = (struct input_event) {
            .input_event_sec = 10, .input_event_usec = 7,
            .type = 3, .code = 4, .value = -10,
        };
        return sizeof(*e);
    } else {
        struct snd_timer_tread *t = p;
        assert(size == sizeof(*t));
        *t = (struct snd_timer_tread) {
            .event = 3, .tstamp = { 12, 42 }, .val = 5,
        };
        return sizeof(*t);
    }
}

static int safe_write(int fd, void *p, size_t size)
{
    struct input_event *e = p;
    assert(size == sizeof(*e));
    assert(e->input_event_sec == 10 && e->input_event_usec == 7);
    assert(e->type == 3 && e->code == 4 && e->value == -10);
    return size;
}

static long delay;
static int device(unsigned cmd, void *p)
{
    switch (cmd) {
    case UBI_IOCATT:
    case UBI_IOCMKVOL:
        *(unsigned char *)p = 13;
        break;
    case SIOCETHTOOL: {
        struct ifreq *ifr = p;
        struct ethtool_value *v = (void *)ifr->ifr_data;
        assert(v->cmd == ETHTOOL_GLINK);
        v->data = 1;
        break;
    }
    case AUTOFS_DEV_IOCTL_OPENMOUNT: {
        struct autofs_dev_ioctl *fs = p;
        assert(fs->size == 27 && !strcmp(fs->path, "/x"));
        fs->ioctlfd = 17;
        break;
    }
    case 0xc0306366: {
        uint8_t *op = p;
        void *key;
        uint32_t ses = 7;

        memcpy(&key, op + 16, sizeof(key));
        assert(key == page + 128);
        memcpy(op + 40, &ses, sizeof(ses));
        break;
    }
    case UI_DEV_CREATE:
    case SNDRV_TIMER_IOCTL_TREAD_OLD:
        break;
    case 0x800474a4:
    case 0xaa06:
        assert(p == page);
        break;
    case I2C_RDWR: {
        struct i2c_rdwr_ioctl_data *data = p;
        assert(data->nmsgs == 1 && data->msgs[0].addr == 0x68);
        assert(data->msgs[0].len == 4 && data->msgs[0].buf == page + 4092);
        break;
    }
    case MEMREADOOB: {
        struct mtd_oob_buf *oob = p;
        assert(oob->ptr == page + 4092);
        oob->start = oob->length;
        break;
    }
    case DRM_IOCTL_VIRTGPU_EXECBUFFER: {
        struct drm_virtgpu_execbuffer *e = p;
        assert(e->command == (uintptr_t)(page + 4092));
        e->fence_fd = 7;
        break;
    }
    case SNDRV_PCM_IOCTL_HW_PARAMS: {
        struct snd_pcm_hw_params *hw = p;
        assert(hw->flags == 3 && hw->rate_num == 48000);
        hw->intervals[SNDRV_PCM_HW_PARAM_BUFFER_SIZE -
                      SNDRV_PCM_HW_PARAM_FIRST_INTERVAL].min = 2048;
        hw->fifo_size = 512;
        break;
    }
    case SNDRV_PCM_IOCTL_SW_PARAMS: {
        struct snd_pcm_sw_params *sw = p;
        assert(sw->avail_min == 256 && sw->stop_threshold == 2048);
        assert(sw->silence_size == (1UL << 62));
        sw->boundary = 1UL << 62;
        break;
    }
    case SNDRV_PCM_IOCTL_CHANNEL_INFO: {
        struct snd_pcm_channel_info *channel = p;
        assert(channel->channel == 1);
        channel->offset = 4096;
        channel->first = 16;
        channel->step = 32;
        break;
    }
    case SNDRV_PCM_IOCTL_DELAY:
        *(long *)p = delay;
        break;
    default:
        assert(false);
    }
    return 0;
}

#include "nac-ioctl.c.inc"

static void test_i2c(void)
{
    uint32_t i2c[] = { 4104, 1, 0x10068, 4, 8188 };

    memcpy(page, i2c, sizeof(i2c));
    assert(nac_ioctl(0, I2C_RDWR, 4096) == 0);
    page[16]++;
    assert(nac_ioctl(0, I2C_RDWR, 4096) == -EFAULT);
    page[4] = 43;
    assert(nac_ioctl(0, I2C_RDWR, 4096) == -EINVAL);
}

static void test_oob(void)
{
    struct arm_oob oob = { 0, 4, 8188 };

    memcpy(page, &oob, sizeof(oob));
    assert(nac_ioctl(0, 0xc00c4d04, 4096) == 0);
    memcpy(&oob, page, sizeof(oob));
    assert(oob.start == 4 && oob.ptr == 8188);
}

static void test_gpu(void)
{
    struct drm_virtgpu_execbuffer exec = { .command = 8188, .size = 4 };

    memcpy(page, &exec, sizeof(exec));
    assert(nac_ioctl(0, 0xc0406442, 4096) == 0);
    memcpy(&exec, page, sizeof(exec));
    assert(exec.command == 8188 && exec.fence_fd == 7);
    exec.num_in_syncobjs = 1;
    memcpy(page, &exec, sizeof(exec));
    assert(nac_ioctl(0, 0xc0406442, 4096) == -EINVAL);
    exec.num_in_syncobjs = 0;
    exec.command += 1ULL << 32;
    memcpy(page, &exec, sizeof(exec));
    assert(nac_ioctl(0, 0xc0406442, 4096) == -EFAULT);
}

static void test_unit(void)
{
    assert(nac_ioctl(0, 0x803c462f, 4096) == -ENOTTY && unsupported == 1);
    path = "/dev/gyro";
    assert(nac_ioctl(0, 0xaa06, 4096) == 0);
    assert(nac_ioctl(0, 0xaa06, 8187) == -EFAULT);
    assert(nac_ioctl(0, 0x800474a4, 4096) == -ENOTTY);
    path = "/dev/lvds_ts";
    assert(nac_ioctl(0, 0x800474a4, 4096) == 0);
    assert(nac_ioctl(0, 0x800474a4, 8170) == -EFAULT);
    assert(nac_ioctl(0, 0x800474a0, 4600) == -EFAULT);
}

static void test_input(void)
{
    arm_opened(9);
    assert(arm_state(9).mode == ARM_INPUT);
    arm_opened(1);
    fd_trans_dup(1, 3);
    assert(nac_ioctl(3, UI_DEV_CREATE, 0) == 0);
    fd_trans_unregister(3);
    assert(arm_state(1).mode == ARM_INPUT);
    page[17] = 0xff;
    assert(arm_events(1, 4097, 32, false) == 16);
    assert(page[17] == 0xff);
    assert(arm_events(1, 4097, 16, true) == 16);
    assert(arm_events(1, 4096, 15, false) == -EINVAL);
    assert(arm_events(1, 8180, 16, false) == -EFAULT);
}

static void test_timer(void)
{
    struct arm_tread t;

    arm_opened(2);
    fd_trans_dup(2, 4);
    memset(page, 1, 4);
    assert(nac_ioctl(2, 0x40045402, 4096) == 0);
    assert(arm_state(4).mode == ARM_TIMER);
    fd_trans_dup(4, 5);
    assert(arm_timer_read(4, 4096, 16) == 16);
    memcpy(&t, page, sizeof(t));
    assert(t.event == 3 && t.sec == 12 && t.nsec == 42 && t.val == 5);
    memset(page, 0, 4);
    assert(nac_ioctl(5, 0x40045402, 4096) == 0);
    assert(arm_state(2).mode == ARM_RAW && arm_state(4).mode == ARM_RAW);
    fd_trans_dup(9, 4);
    assert(arm_state(4).mode == ARM_INPUT && arm_state(5).mode == ARM_RAW);
}

static void test_ethtool(void)
{
    uint32_t words[48] = { [4] = 4224, [32] = ETHTOOL_GLINK };

    memcpy(page, words, sizeof(words));
    assert(nac_ioctl(0, SIOCETHTOOL, 4096) == 0);
    memcpy(words, page, sizeof(words));
    assert(words[4] == 4224 && words[33] == 1);
    page[128] = 0xff;
    assert(nac_ioctl(0, SIOCETHTOOL, 4096) == -EOPNOTSUPP);
}

static void test_mount(void)
{
    uint32_t words[6] = { [2] = 27 };

    memcpy(page, words, 24);
    memcpy(page + 24, "/x", 3);
    assert(nac_ioctl(0, AUTOFS_DEV_IOCTL_OPENMOUNT, 4096) == 0);
    memcpy(words, page, 24);
    assert(words[3] == 17);
    page[11] = 1;
    assert(nac_ioctl(0, AUTOFS_DEV_IOCTL_OPENMOUNT, 4096) == -EINVAL);
}

static void test_random(void)
{
    struct rand_pool_info bad = { .buf_size = -1 };

    memcpy(page, &bad, sizeof(bad));
    assert(nac_ioctl(0, RNDADDENTROPY, 4096) == -EINVAL);
}

static void test_crypt(void)
{
    struct arm_session session = { .keylen = 16, .key = 4224 };
    struct arm_crypt crypt = { .len = 16, .src = 8188 };

    memcpy(page, &session, sizeof(session));
    assert(nac_ioctl(0, ARM_CIOCGSESSION, 4096) == 0);
    memcpy(&session, page, sizeof(session));
    assert(session.key == 4224 && session.ses == 7);
    memcpy(page, &crypt, sizeof(crypt));
    assert(nac_ioctl(0, ARM_CIOCCRYPT, 4096) == -EFAULT);
}

static void test_ubi(void)
{
    unsigned cmds[] = { UBI_IOCATT, UBI_IOCMKVOL };

    copy_mapping = true;
    for (unsigned i = 0; i < ARRAY_SIZE(cmds); i++) {
        page[0] = 0;
        read_only = true;
        assert(nac_ioctl(0, cmds[i], 4096) == -EFAULT);
        read_only = false;
        assert(nac_ioctl(0, cmds[i], 4096) == 0 && page[0] == 13);
    }
    copy_mapping = false;
}

static void test_pcm(void)
{
    uint32_t words[151] = { [0] = 3, [132] = 48000 };
    memcpy(page, words, sizeof(words));
    page[604] = 0xff;
    assert(nac_ioctl(0, 0xc25c4111, 4096) == 0);
    memcpy(words, page, sizeof(words));
    assert(words[134] == 512 && page[604] == 0xff);

    words[3] = 256;
    words[6] = 2048;
    words[8] = 1U << 30;
    words[9] = 1U << 29; /* stale, must use HW_PARAMS instead */
    assert(arm_pcm_boundary(3000, INT32_MAX) == (3000U << 19));
    memcpy(page, words, 104);
    assert(nac_ioctl(0, 0xc0684113, 4096) == 0);
    memcpy(words, page, 104);
    assert(words[9] == 1U << 30);

    words[0] = 1;
    memcpy(page, words, 16);
    assert(nac_ioctl(0, 0x80104132, 4096) == 0);
    memcpy(words, page, 16);
    assert(words[1] == 4096 && words[2] == 16 && words[3] == 32);

    delay = -32;
    assert(nac_ioctl(0, 0x80044121, 8188) == 0);
    delay = 1UL << 32;
    assert(nac_ioctl(0, 0x80044121, 8188) == -EOVERFLOW);
    assert(nac_ioctl(0, 0x80044121, 8189) == -EFAULT);
    memcpy(words, page + 4092, 4);
    assert((int32_t)words[0] == -32);
}

int main(void)
{
    test_pcm();
    test_i2c();
    test_oob();
    test_gpu();
    test_unit();
    test_input();
    test_timer();
    test_ethtool();
    test_mount();
    test_random();
    test_crypt();
    test_ubi();
    for (unsigned i = 0; i < target_fd_max; i++) {
        fd_trans_unregister(i);
    }
    free(target_fd_trans);
}
