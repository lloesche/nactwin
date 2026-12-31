/* Exercise the patched converters against a native LP64 device double.
 * Only one page at guest address 0x1000 exists in this fixture.
 */
#define _GNU_SOURCE
#include <assert.h>
#include <errno.h>
#include <stdlib.h>
#include <mtd/ubi-user.h>
#include <sys/socket.h>
#include <netinet/in.h>
#include <sys/uio.h>
#include <linux/fs.h>
#include <limits.h>
#include <sys/stat.h>
#include <net/if.h>
#include <linux/random.h>
#include <linux/limits.h>
#include <linux/ethtool.h>
#include <linux/sockios.h>
#include <linux/auto_dev-ioctl.h>
#include <sys/sysmacros.h>
#include <linux/uinput.h>
#include <linux/wireless.h>
#include <linux/netfilter_ipv4/ip_tables.h>
#include <linux/netfilter_ipv6/ip6_tables.h>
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
struct target_iovec {
    abi_ulong iov_base, iov_len;
};
#define tswapal(x) (x)
#define VERIFY_READ 0
#define VERIFY_WRITE 1
#define TARGET_E2BIG E2BIG
#define TARGET_EAGAIN EAGAIN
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
static _Alignas(8) unsigned char shadow[4096];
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
    switch (fd) {
    case 1:
        st->st_rdev = makedev(10, 223);
        break;
    case 2:
        st->st_rdev = makedev(116, 33);
        break;
    case 9:
        st->st_rdev = makedev(13, 65);
        break;
    default:
        st->st_rdev = makedev(116, 1);
    }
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
    case SIOCGIWESSID: {
        struct iwreq *req = p;

        assert(!strcmp(req->ifr_name, "wlan0"));
        assert(req->u.data.pointer == page + 128);
        assert(req->u.data.length == 33 && req->u.data.flags == 7);
        memcpy(req->u.data.pointer, "wifi", 4);
        req->u.data.length = 4;
        req->u.data.flags = 3;
        break;
    }
    case SIOCSIWSCAN:
        assert(!((struct iwreq *)p)->u.data.pointer);
        break;
    case 0x7511:
        assert((uintptr_t)p == 42);
        break;
    case 0x80017513:
    case 0x800c7518:
        assert(!p);
        break;
    case 0x80047501:
    case 0xc0240004:
    case 1:
        assert(p == page);
        break;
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
    case I2C_SLAVE:
        assert((uintptr_t)p == 0x10);
        break;
    case I2C_RDWR: {
        struct i2c_rdwr_ioctl_data *data = p;
        assert(data->nmsgs == 1 && data->msgs[0].addr == 0x68);
        assert(data->msgs[0].len == 4 && data->msgs[0].buf == page + 4092);
        break;
    }
    case MEMWRITEOOB: {
        struct mtd_oob_buf *oob = p;

        assert(oob->ptr == page + 4092 && oob->length == 4);
        oob->length = 2;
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
    case SNDRV_PCM_IOCTL_HW_REFINE:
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
        assert(channel->channel <= 1);
        channel->offset = 4096;
        channel->first = 16;
        channel->step = 32;
        break;
    }
    case SNDRV_PCM_IOCTL_REWIND:
    case SNDRV_PCM_IOCTL_FORWARD: {
        snd_pcm_uframes_t *frames = p;

        if (*frames == 0xdeadbeefU) {
            *frames = (snd_pcm_uframes_t)-EPIPE;
            return -EPIPE;
        }
        if (*frames == 0xfeedfaceU) {
            *frames = (snd_pcm_uframes_t)1UL << 32;
            break;
        }
        assert(*frames == 4642);
        *frames = cmd == SNDRV_PCM_IOCTL_REWIND ? 4600 : 4601;
        break;
    }
    case SNDRV_PCM_IOCTL_WRITEI_FRAMES:
    case SNDRV_PCM_IOCTL_READI_FRAMES: {
        struct snd_xferi *transfer = p;

        /* 4 bytes per frame, by the step above. */
        assert(transfer->frames == 256 && transfer->buf == page + 3072);
        if (cmd == SNDRV_PCM_IOCTL_READI_FRAMES) {
            memset(transfer->buf, 7, 1024);
        }
        transfer->result = 200;
        break;
    }
    case SNDRV_PCM_IOCTL_PAUSE:
        assert((uintptr_t)p == 1);
        break;
    case SNDRV_PCM_IOCTL_DRAIN:
    case SNDRV_PCM_IOCTL_RESET:
    case SNDRV_PCM_IOCTL_RESUME:
    case SNDRV_PCM_IOCTL_HWSYNC:
        assert(!p);
        break;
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
    assert(nac_ioctl(0, I2C_SLAVE, 0x10) == 0);
}

static void test_oob(void)
{
    struct arm_oob oob = { 0, 4, 8188 };

    memcpy(page, &oob, sizeof(oob));
    assert(nac_ioctl(0, 0xc00c4d04, 4096) == 0);
    memcpy(&oob, page, sizeof(oob));
    assert(oob.start == 4 && oob.ptr == 8188);
    assert(nac_ioctl(0, 0xc00c4d03, 4096) == 0);
    memcpy(&oob, page, sizeof(oob));
    assert(oob.length == 2 && oob.ptr == 8188);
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

/* The gyro driver's command is a register byte and a transfer length,
 * see gyro_ioctl in emu/kernel/nac-positioning.patch. Emit the LVDS
 * entries for comparison with the driver's Rust table in commands.py. */
static void test_commands(void)
{
    for (size_t i = 0; i < ARRAY_SIZE(arm_ioctls); i++) {
        const ArmIoctl *op = &arm_ioctls[i];

        for (size_t j = 0; j < i; j++) {
            assert(op->cmd != arm_ioctls[j].cmd);
        }
        if (!op->device) {
            continue;
        }
        if (!strcmp(op->device, "/dev/gyro")) {
            assert(op->cmd <= UINT16_MAX && op->kind == ARM_BUFFER);
            assert(op->access == VERIFY_WRITE && op->size == (op->cmd & 0xff));
            assert(op->size > 0 && op->size <= I2C_SMBUS_BLOCK_MAX);
        } else if (!strcmp(op->device, "/dev/lvds_ts")) {
            assert(op->kind == ARM_BUFFER || op->kind == ARM_VALUE);
            printf("%x %s %u\n", op->cmd, op->kind == ARM_VALUE ? "value" :
                   op->access == VERIFY_READ ? "reads" : "writes", op->size);
        }
    }
}

static void test_unit(void)
{
    assert(nac_ioctl(0, 0x803c462f, 4096) == -ENOTTY && unsupported == 1);
    path = "/dev/pps_timestamp";
    assert(nac_ioctl(0, 1, 4096) == 0);
    assert(nac_ioctl(0, 1, 8189) == -EFAULT);
    path = "/dev/vlow";
    assert(nac_ioctl(0, 0xc0240004, 4096) == 0);
    assert(nac_ioctl(0, 0xc0240004, 8157) == -EFAULT);
    path = "/dev/gyro";
    assert(nac_ioctl(0, 0xaa06, 4096) == 0);
    assert(nac_ioctl(0, 0xaa06, 8187) == -EFAULT);
    assert(nac_ioctl(0, 0x800474a4, 4096) == -ENOTTY);
    path = "/dev/lvds_ts";
    assert(nac_ioctl(0, 0x800474a4, 4096) == 0);
    assert(nac_ioctl(0, 0x800474a4, 8170) == -EFAULT);
    assert(nac_ioctl(0, 0x800474a0, 4600) == -EFAULT);
}

static void test_wireless(void)
{
    struct arm_iwreq req = { .name = "wlan0", .ptr = 4224, .length = 256, .flags = 7 };

    memcpy(page, &req, sizeof(req));
    assert(nac_ioctl(0, SIOCGIWESSID, 4096) == 0);
    memcpy(&req, page, sizeof(req));
    assert(req.ptr == 4224 && req.flags == 3 && req.length == 4);
    assert(!memcmp(page + 128, "wifi", 4));
    req.ptr = 8190;
    memcpy(page, &req, sizeof(req));
    assert(nac_ioctl(0, SIOCGIWSCAN, 4096) == -EFAULT);
    req.length = 34;
    memcpy(page, &req, sizeof(req));
    assert(nac_ioctl(0, SIOCSIWESSID, 4096) == -E2BIG);
    memset(page, 0, sizeof(req));
    assert(nac_ioctl(0, SIOCSIWSCAN, 4096) == 0);
    assert(nac_ioctl(0, SIOCGIWAPLIST, 4096) == -ENOTTY);
}

static void test_unifi(void)
{
    path = "/dev/vlow";
    assert(nac_ioctl(0, 0x7511, 42) == -ENOTTY);
    path = "/dev/unifi0";
    assert(nac_ioctl(0, 0x7511, 42) == 0);
    assert(nac_ioctl(0, 0x80017513, 0) == 0);
    assert(nac_ioctl(0, 0x800c7518, 0) == 0);
    path = "/dev/unifiudi0";
    assert(nac_ioctl(0, 0x80047501, 4096) == 0);
    assert(nac_ioctl(0, 0x80047501, 8189) == -EFAULT);
}

static void test_input(void)
{
    struct target_iovec vec[] = { { 4097, 32 }, { 8180, 16 } };

    path = "/dev/snd/controlC0";
    arm_opened(8);
    assert(!arm_file_locked(8, false));
    assert(!fd_trans_records(8, false));
    arm_opened(9);
    assert(fd_trans_records(9, false) == arm_input_read);
    arm_opened(1);
    fd_trans_dup(1, 3);
    assert(nac_ioctl(3, UI_DEV_CREATE, 0) == 0);
    fd_trans_unregister(3);
    assert(fd_trans_records(1, false) == arm_input_read);
    assert(fd_trans_records_v2(1, false, -1, -1) == arm_input_read);
    assert(!fd_trans_records_v2(1, false, -1, 0));
    assert(!fd_trans_records_v2(1, true, 0, -1));
    page[17] = 0xff;
    assert(fd_trans_records(1, false)(1, 4097, 32) == 16);
    assert(page[17] == 0xff);
    assert(fd_trans_records(1, true)(1, 4097, 16) == 16);
    memcpy(page + 128, vec, sizeof(vec));
    assert(record_vector(arm_input_read, 1, 4224, 2, 0) == 16);
    assert(record_vector(arm_input_read, 1, 4224, 2, RWF_NOWAIT) == -EOPNOTSUPP);
    assert(record_vector(arm_input_write, 1, 8188, 1, 0) == -EFAULT);
    assert(arm_input_read(1, 4096, 15) == -EINVAL);
    assert(arm_input_read(1, 8180, 16) == -EFAULT);
}

static void test_timer(void)
{
    struct arm_tread t;
    struct target_iovec vec[] = { { 4224, 16 }, { 4256, 16 } };
    abi_long ret;

    arm_opened(2);
    fd_trans_dup(2, 4);
    memset(page, 1, 4);
    assert(nac_ioctl(2, 0x40045402, 4096) == 0);
    assert(fd_trans_records(4, false) == arm_timer_read);
    fd_trans_dup(4, 5);
    /* The first result overwrites both vector entries. */
    memcpy(page + 128, vec, sizeof(vec));
    ret = record_vector(fd_trans_records(4, false), 4, 4224, 2, 0);
    assert(ret == 32 && page[160] == 3);
    vec[1].iov_len = UINT32_MAX;
    memcpy(page + 128, vec, sizeof(vec));
    ret = record_vector(fd_trans_records(4, false), 4, 4224, 2, 0);
    assert(ret == -EINVAL && !memcmp(page + 128, vec, sizeof(vec)));
    assert(arm_timer_read(4, 4096, 16) == 16);
    memcpy(&t, page, sizeof(t));
    assert(t.event == 3 && t.sec == 12 && t.nsec == 42 && t.val == 5);
    memset(page, 0, 4);
    assert(nac_ioctl(5, 0x40045402, 4096) == 0);
    assert(fd_trans_records(2, false) == NULL && fd_trans_records(4, false) == NULL);
    fd_trans_dup(9, 4);
    assert(fd_trans_records(4, false) == arm_input_read && fd_trans_records(5, false) == NULL);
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
    path = "/dev/snd/pcmC0D0p";
    arm_opened(0);
    fd_trans_dup(0, 6);
    memcpy(page, words, sizeof(words));
    page[604] = 0xff;
    assert(nac_ioctl(0, ARM_HW_REFINE, 4096) == 0);
    assert(arm_pcm_frames(6) == 0);
    assert(nac_ioctl(0, 0xc25c4111, 4096) == 0);
    memcpy(words, page, sizeof(words));
    assert(words[134] == 512 && page[604] == 0xff);

    words[3] = 256;
    words[6] = 2048;
    words[8] = 1U << 30;
    words[9] = 1U << 29; /* stale, must use HW_PARAMS instead */
    assert(arm_pcm_boundary(3000, INT32_MAX) == (3000U << 19));
    memcpy(page, words, 104);
    assert(nac_ioctl(6, 0xc0684113, 4096) == 0);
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

static void test_pcm_frames(void)
{
    static const unsigned plain[] = { 0x4122, 0x4141, 0x4144, 0x4147 };
    static const unsigned moves[] = { 0x40044146, 0x40044149 };
    static const unsigned transfers[] = { 0x400c4150, 0x800c4151 };

    path = "/dev/snd/pcmC0D0p";
    for (unsigned i = 0; i < ARRAY_SIZE(plain); i++) {
        assert(nac_ioctl(0, plain[i], 0) == 0);
    }
    assert(nac_ioctl(0, 0x40044145, 1) == 0);
    for (unsigned i = 0; i < ARRAY_SIZE(moves); i++) {
        uint32_t count = 4642;

        memcpy(page, &count, sizeof(count));
        assert(nac_ioctl(0, moves[i], 4096) == 0);
        memcpy(&count, page, sizeof(count));
        assert(count == 4600 + i);

        /* Kernel error leaves the guest's count untouched. */
        count = 0xdeadbeefU;
        memcpy(page, &count, sizeof(count));
        assert(nac_ioctl(0, moves[i], 4096) == -EPIPE);
        memcpy(&count, page, sizeof(count));
        assert(count == 0xdeadbeefU);

        /* Returned count above 32 bits reports EOVERFLOW without clobbering guest memory. */
        count = 0xfeedfaceU;
        memcpy(page, &count, sizeof(count));
        assert(nac_ioctl(0, moves[i], 4096) == -EOVERFLOW);
        memcpy(&count, page, sizeof(count));
        assert(count == 0xfeedfaceU);

        /* Unmapped or read-only guest pointer fails with EFAULT before reaching the kernel. */
        assert(nac_ioctl(0, moves[i], 8189) == -EFAULT);
        read_only = true;
        assert(nac_ioctl(0, moves[i], 4096) == -EFAULT);
        read_only = false;
    }
    for (unsigned i = 0; i < ARRAY_SIZE(transfers); i++) {
        /* The last 256 frames of the page, and one more. */
        uint32_t words[] = { 0, 4096 + 3072, 256 };

        memcpy(page, words, sizeof(words));
        assert(nac_ioctl(0, transfers[i], 4096) == 0);
        memcpy(words, page, sizeof(words));
        assert(words[0] == 200 && words[1] == 4096 + 3072 && words[2] == 256);
        words[2]++;
        memcpy(page, words, sizeof(words));
        assert(nac_ioctl(0, transfers[i], 4096) == -EFAULT);
        words[2] = UINT32_MAX;
        memcpy(page, words, sizeof(words));
        assert(nac_ioctl(0, transfers[i], 4096) == -EFAULT);
    }
    assert(page[3072] == 7 && page[4095] == 7);
}

/* The socket double returns a rule, then checks the same bytes on replace. */
static const struct ipt_entry rule4 = { .next_offset = sizeof(struct ipt_entry), .nfcache = 42 };
static const struct ip6t_entry rule6 = { .next_offset = sizeof(struct ip6t_entry), .nfcache = 99 };

struct netfilter_family {
    int level;
    const char *name;
    const void *rule;
    size_t rule_size;
    int rev_match;
    int rev_target;
};

static const struct netfilter_family netfilter_families[] = {
    { SOL_IP, "mangle", &rule4, sizeof(rule4),
      IPT_SO_GET_REVISION_MATCH, IPT_SO_GET_REVISION_TARGET },
    { SOL_IPV6, "filter", &rule6, sizeof(rule6),
      IP6T_SO_GET_REVISION_MATCH, IP6T_SO_GET_REVISION_TARGET },
};

static const struct netfilter_family *netfilter_for(int level)
{
    assert(level == SOL_IP || level == SOL_IPV6);
    return &netfilter_families[level == SOL_IPV6];
}

static bool netfilter_limit_mode;
static int netfilter_inject_eagain;
static uint8_t netfilter_host_entries[2048];
static uint32_t netfilter_host_size;
static uint32_t netfilter_host_hooks;
static uint32_t netfilter_host_hook_entry[NF_INET_NUMHOOKS];
static uint32_t netfilter_host_underflow[NF_INET_NUMHOOKS];

static int table_get(int fd, int level, int option, void *buf, socklen_t *len)
{
    const struct netfilter_family *fam = netfilter_for(level);

    assert(buf != page);
    if (option == fam->rev_match || option == fam->rev_target) {
        const struct xt_get_revision *query = buf;
        assert(buf == shadow && *len == sizeof(*query) && !strcmp(query->name, "MARK"));
        return query->revision;
    }
    if (netfilter_limit_mode) {
        if (option == IPT_SO_GET_INFO) {
            struct ipt_getinfo *info = buf;
            assert(*len == sizeof(*info) && !strcmp(info->name, "filter"));
            info->valid_hooks = netfilter_host_hooks;
            memcpy(info->hook_entry, netfilter_host_hook_entry, sizeof(info->hook_entry));
            memcpy(info->underflow, netfilter_host_underflow, sizeof(info->underflow));
            info->num_entries = 3;
            info->size = netfilter_host_size;
        } else {
            struct ipt_get_entries *entries = buf;
            assert(option == IPT_SO_GET_ENTRIES && !strcmp(entries->name, "filter"));
            if (netfilter_inject_eagain > 0) {
                netfilter_inject_eagain--;
                return -EAGAIN;
            }
            assert(entries->size == netfilter_host_size);
            assert(*len == sizeof(*entries) + netfilter_host_size);
            memcpy(entries->entrytable, netfilter_host_entries, netfilter_host_size);
        }
        return 0;
    }
    assert(!strcmp(buf, fam->name));
    if (option == IPT_SO_GET_INFO) {
        struct ipt_getinfo *info = buf;
        assert(*len == sizeof(*info));
        info->size = fam->rule_size;
    } else {
        struct ipt_get_entries *entries = buf;
        assert(option == IPT_SO_GET_ENTRIES && entries->size == fam->rule_size);
        assert(*len == sizeof(*entries) + fam->rule_size);
        memcpy(entries->entrytable, fam->rule, fam->rule_size);
    }
    return 0;
}

static int table_set(int fd, int level, int option, const void *buf, socklen_t len)
{
    const struct netfilter_family *fam = netfilter_for(level);

    if (netfilter_limit_mode) {
        const struct ipt_replace *table = buf;
        assert(option == IPT_SO_SET_REPLACE && buf != page && !strcmp(table->name, "filter"));
        assert(len == sizeof(*table) + table->size && table->size <= sizeof(netfilter_host_entries));
        assert(table->num_counters == 3 && (void *)table->counters == shadow);
        netfilter_host_hooks = table->valid_hooks;
        memcpy(netfilter_host_hook_entry, table->hook_entry, sizeof(table->hook_entry));
        memcpy(netfilter_host_underflow, table->underflow, sizeof(table->underflow));
        netfilter_host_size = table->size;
        memcpy(netfilter_host_entries, table->entries, table->size);
        return 0;
    }
    assert(!strcmp(buf, fam->name));
    if (option == IPT_SO_SET_REPLACE) {
        const struct ipt_replace *table = buf;
        assert(buf != page && len == sizeof(*table) + fam->rule_size);
        assert(!memcmp(table->entries, fam->rule, fam->rule_size));
        assert(table->num_counters == 1 && (void *)table->counters == shadow);
        table->counters[0].bcnt = 1ULL << 40;
    } else {
        const struct xt_counters_info *info = buf;
        assert(option == IPT_SO_SET_ADD_COUNTERS && buf == shadow);
        assert(len == sizeof(*info) + sizeof(struct xt_counters));
        assert(info->num_counters == 1 && info->counters[0].bcnt == 1ULL << 40);
    }
    return 0;
}

static void free_pointer(void *address)
{
    void *p;
    memcpy(&p, address, sizeof(p));
    free(p);
}

#define G_STATIC_ASSERT(cond) _Static_assert(cond, #cond)
#define g_autofree __attribute__((cleanup(free_pointer)))
#define g_malloc malloc
#define get_user_u32(v, addr) copy_from_user(&(v), addr, sizeof(v))
#define put_user_u32(v, addr) copy_to_user(addr, &(v), sizeof(v))
#define getsockopt table_get
#define setsockopt table_set
#include "nac-netfilter.c.inc"
#undef getsockopt
#undef setsockopt

static void test_netfilter(void)
{
    enum { base = 4096, length = base + 2048, counters = base + 2560 };

    copy_mapping = true;
    for (size_t i = 0; i < ARRAY_SIZE(netfilter_families); i++) {
        const struct netfilter_family *fam = &netfilter_families[i];
        struct ipt_getinfo info = { 0 };
        struct ipt_get_entries entries = { .size = fam->rule_size };
        struct ipt_replace table = { .size = fam->rule_size, .num_counters = 1 };
        struct xt_counters_info add = { .num_counters = 1 };
        struct xt_get_revision query = { .name = "MARK", .revision = 2 };
        uint32_t len = sizeof(query);
        uint32_t arm_pointer[2] = { counters, 0xdeadbeef };

        memset(page, 0, sizeof(page));
        strcpy(info.name, fam->name);
        strcpy(entries.name, fam->name);
        strcpy(table.name, fam->name);
        strcpy(add.name, fam->name);

        copy_to_user(base, &query, len);
        copy_to_user(length, &len, sizeof(len));
        assert(nac_get_table(0, fam->level, fam->rev_match, base, length) == 2);
        assert(nac_get_table(0, fam->level, fam->rev_target, base, length) == 2);

        len = sizeof(info);
        copy_to_user(base, &info, len);
        copy_to_user(length, &len, sizeof(len));
        assert(nac_get_table(0, fam->level, IPT_SO_GET_INFO, base, length) == 0);
        copy_from_user(&info, base, sizeof(info));
        assert(info.size == fam->rule_size);

        len = sizeof(entries) + info.size;
        copy_to_user(base, &entries, sizeof(entries));
        copy_to_user(length, &len, sizeof(len));
        assert(nac_get_table(0, fam->level, IPT_SO_GET_ENTRIES, base, length) == 0);
        memmove(page + sizeof(table), page + sizeof(entries), info.size);
        memcpy(&table.counters, arm_pointer, sizeof(arm_pointer));
        copy_to_user(base, &table, sizeof(table));
        assert(nac_replace_table(0, fam->level, base, sizeof(table) + info.size) == 0);
        assert(!memcmp(page, &table, sizeof(table)));

        copy_to_user(base, &add, sizeof(add));
        copy_from_user(page + sizeof(add), counters, sizeof(struct xt_counters));
        assert(nac_add_counters(0, fam->level, base, sizeof(add) + sizeof(struct xt_counters)) == 0);
    }

    /* Round-trip a three-entry table for both IPv4 and IPv6 combining:
     *  - entry 0: `string` + two `limit` matches, jumping across entry 1 to entry 2;
     *  - entry 1: `connlimit` + `limit` match, jumping to entry 2;
     *  - entry 2: underflow ACCEPT entry.
     * Verifies multi-limit expansion (+16 / +8 B), non-limit match preservation,
     * standard-target jump verdict and underflow offset remapping, kernel-private
     * pointer scrubbing, and -EAGAIN / -EINVAL handling. */
    netfilter_limit_mode = true;
    for (int f = 0; f < 2; f++) {
        int level = f == 0 ? SOL_IP : SOL_IPV6;
        struct nac_entry_layout lo = nac_entry_layout_for(level);
        const uint16_t str_match_size = (uint16_t)(sizeof(struct xt_entry_match) + 160);
        const uint16_t cl_match_size = (uint16_t)(sizeof(struct xt_entry_match) + 32);
        /* Entry 0: string + 2x limit + standard target */
        uint16_t arm_r0_t = (uint16_t)(lo.hdr + str_match_size + 2 * NAC_LIMIT_ARM_MATCH_SIZE);
        uint16_t arm_r0_n = (uint16_t)(arm_r0_t + sizeof(struct xt_standard_target));
        /* Entry 1: connlimit + 1x limit + standard target */
        uint16_t arm_r1_t = (uint16_t)(lo.hdr + cl_match_size + NAC_LIMIT_ARM_MATCH_SIZE);
        uint16_t arm_r1_n = (uint16_t)(arm_r1_t + sizeof(struct xt_standard_target));
        /* Entry 2: underflow ACCEPT */
        uint32_t arm_r2_off = (uint32_t)arm_r0_n + (uint32_t)arm_r1_n;
        uint16_t arm_r2_t = (uint16_t)lo.hdr;
        uint16_t arm_r2_n = (uint16_t)(arm_r2_t + sizeof(struct xt_standard_target));
        uint32_t arm_total = arm_r2_off + (uint32_t)arm_r2_n;

        uint16_t host_r0_t = (uint16_t)(lo.hdr + str_match_size + 2 * NAC_LIMIT_HOST_MATCH_SIZE);
        uint16_t host_r0_n = (uint16_t)(host_r0_t + sizeof(struct xt_standard_target));
        uint16_t host_r1_t = (uint16_t)(lo.hdr + cl_match_size + NAC_LIMIT_HOST_MATCH_SIZE);
        uint16_t host_r1_n = (uint16_t)(host_r1_t + sizeof(struct xt_standard_target));
        uint32_t host_r2_off = (uint32_t)host_r0_n + (uint32_t)host_r1_n;
        uint32_t host_total = host_r2_off + (uint32_t)arm_r2_n;

        struct ipt_replace table = { 0 };
        struct ipt_getinfo info = { 0 };
        struct ipt_get_entries entries = { .size = arm_total };
        struct xt_entry_match str_match = { .u.match_size = str_match_size };
        struct xt_entry_match cl_match = { .u.match_size = cl_match_size };
        struct xt_entry_match lim_match = { .u.match_size = NAC_LIMIT_ARM_MATCH_SIZE };
        struct xt_standard_target jmp_r2 = { .target.u.target_size = sizeof(jmp_r2),
                                             .verdict = (int)arm_r2_off };
        struct xt_standard_target accept_tgt = { .target.u.target_size = sizeof(accept_tgt),
                                                 .verdict = -2 };
        uint8_t str_payload[160] = { 0, 0, 0xff, 0xff, 'b', 'm' };
        uint8_t cl_payload[32] = { 0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0,
                                   0, 0, 0, 0, 0, 0, 0, 0, 10 };
        uint32_t rate0a[2] = { 24000, 100 };
        uint32_t rate0b[2] = { 1000, 5 };
        uint32_t rate1[2] = { 5000, 20 };
        uint32_t arm_pointer[2] = { counters, 0xdeadbeef };
        uint32_t len;
        uint8_t arm_buf[1280];

        memset(page, 0, sizeof(page));
        memset(arm_buf, 0, sizeof(arm_buf));
        strcpy(table.name, "filter");
        strcpy(info.name, "filter");
        strcpy(entries.name, "filter");
        strcpy(str_match.u.user.name, "string");
        str_match.u.user.revision = 1;
        strcpy(cl_match.u.user.name, "connlimit");
        cl_match.u.user.revision = 1;
        strcpy(lim_match.u.user.name, "limit");

        /* Entry 0 */
        nac_write_entry_offsets(lo, arm_buf, arm_r0_t, arm_r0_n);
        memcpy(arm_buf + lo.hdr, &str_match, sizeof(str_match));
        memcpy(arm_buf + lo.hdr + sizeof(str_match), str_payload, sizeof(str_payload));
        memcpy(arm_buf + lo.hdr + str_match_size, &lim_match, sizeof(lim_match));
        memcpy(arm_buf + lo.hdr + str_match_size + sizeof(lim_match), rate0a, sizeof(rate0a));
        memcpy(arm_buf + lo.hdr + str_match_size + NAC_LIMIT_ARM_MATCH_SIZE,
               &lim_match, sizeof(lim_match));
        memcpy(arm_buf + lo.hdr + str_match_size + NAC_LIMIT_ARM_MATCH_SIZE + sizeof(lim_match),
               rate0b, sizeof(rate0b));
        memcpy(arm_buf + arm_r0_t, &jmp_r2, sizeof(jmp_r2));

        /* Entry 1 */
        nac_write_entry_offsets(lo, arm_buf + arm_r0_n, arm_r1_t, arm_r1_n);
        memcpy(arm_buf + arm_r0_n + lo.hdr, &cl_match, sizeof(cl_match));
        memcpy(arm_buf + arm_r0_n + lo.hdr + sizeof(cl_match), cl_payload, sizeof(cl_payload));
        memcpy(arm_buf + arm_r0_n + lo.hdr + cl_match_size, &lim_match, sizeof(lim_match));
        memcpy(arm_buf + arm_r0_n + lo.hdr + cl_match_size + sizeof(lim_match),
               rate1, sizeof(rate1));
        memcpy(arm_buf + arm_r0_n + arm_r1_t, &jmp_r2, sizeof(jmp_r2));

        /* Entry 2 */
        nac_write_entry_offsets(lo, arm_buf + arm_r2_off, arm_r2_t, arm_r2_n);
        memcpy(arm_buf + arm_r2_off + arm_r2_t, &accept_tgt, sizeof(accept_tgt));

        table.valid_hooks = 1u << 1;
        table.num_entries = 3;
        table.size = arm_total;
        table.hook_entry[1] = 0;
        table.underflow[1] = arm_r2_off;
        table.num_counters = 3;
        memcpy(&table.counters, arm_pointer, sizeof(arm_pointer));

        copy_to_user(base, &table, sizeof(table));
        copy_to_user(base + sizeof(table), arm_buf, arm_total);
        assert(nac_replace_table(0, level, base, sizeof(table) + arm_total) == 0);

        /* Verify host-side expansion: +16 B on entry 0, +8 B on entry 1, remapped jumps/hooks. */
        assert(netfilter_host_size == host_total);
        assert(netfilter_host_hook_entry[1] == 0);
        assert(netfilter_host_underflow[1] == host_r2_off);
        {
            uint16_t t_off, n_off;
            struct xt_entry_match hm;
            struct xt_rateinfo hr;
            struct xt_standard_target ht;
            size_t lim0a_off = lo.hdr + str_match_size;
            size_t lim0b_off = lim0a_off + NAC_LIMIT_HOST_MATCH_SIZE;
            size_t lim1_off = (size_t)host_r0_n + lo.hdr + cl_match_size;

            /* Entry 0 checks */
            nac_read_entry_offsets(lo, netfilter_host_entries, &t_off, &n_off);
            assert(t_off == host_r0_t && n_off == host_r0_n);
            assert(!memcmp(netfilter_host_entries + lo.hdr + sizeof(str_match),
                           str_payload, sizeof(str_payload)));
            memcpy(&hm, netfilter_host_entries + lim0a_off, sizeof(hm));
            assert(hm.u.match_size == NAC_LIMIT_HOST_MATCH_SIZE);
            memcpy(&hr, netfilter_host_entries + lim0a_off + sizeof(hm), sizeof(hr));
            assert(hr.avg == 24000 && hr.burst == 100 && hr.prev == 0 && hr.master == NULL);
            memcpy(&hm, netfilter_host_entries + lim0b_off, sizeof(hm));
            assert(hm.u.match_size == NAC_LIMIT_HOST_MATCH_SIZE);
            memcpy(&hr, netfilter_host_entries + lim0b_off + sizeof(hm), sizeof(hr));
            assert(hr.avg == 1000 && hr.burst == 5 && hr.prev == 0 && hr.master == NULL);
            memcpy(&ht, netfilter_host_entries + host_r0_t, sizeof(ht));
            assert(ht.verdict == (int)host_r2_off);

            /* Entry 1 checks */
            nac_read_entry_offsets(lo, netfilter_host_entries + host_r0_n, &t_off, &n_off);
            assert(t_off == host_r1_t && n_off == host_r1_n);
            assert(!memcmp(netfilter_host_entries + host_r0_n + lo.hdr + sizeof(cl_match),
                           cl_payload, sizeof(cl_payload)));
            memcpy(&hm, netfilter_host_entries + lim1_off, sizeof(hm));
            assert(hm.u.match_size == NAC_LIMIT_HOST_MATCH_SIZE);
            memcpy(&hr, netfilter_host_entries + lim1_off + sizeof(hm), sizeof(hr));
            assert(hr.avg == 5000 && hr.burst == 20 && hr.prev == 0 && hr.master == NULL);
            memcpy(&ht, netfilter_host_entries + host_r0_n + host_r1_t, sizeof(ht));
            assert(ht.verdict == (int)host_r2_off);

            /* Populate kernel-private fields in all 3 limits to prove GET_ENTRIES scrubs them. */
            size_t lim_offs[3] = { lim0a_off, lim0b_off, lim1_off };
            for (int k = 0; k < 3; k++) {
                memcpy(&hr, netfilter_host_entries + lim_offs[k] + sizeof(hm), sizeof(hr));
                hr.prev = 0x123456789abcdef0UL + (unsigned long)k;
                hr.credit = 0x11223344U + (unsigned)k;
                hr.master = (struct xt_limit_priv *)(uintptr_t)(0xdeadbeefcafebabeULL + k);
                memcpy(netfilter_host_entries + lim_offs[k] + sizeof(hm), &hr, sizeof(hr));
            }
        }

        /* Verify GET_INFO retries on a transient -EAGAIN and reports ARM32-adjusted sizes. */
        netfilter_inject_eagain = 1;
        len = sizeof(info);
        copy_to_user(base, &info, len);
        copy_to_user(length, &len, sizeof(len));
        assert(nac_get_table(0, level, IPT_SO_GET_INFO, base, length) == 0);
        assert(netfilter_inject_eagain == 0);
        copy_from_user(&info, base, sizeof(info));
        assert(info.size == arm_total);
        assert(info.hook_entry[1] == 0 && info.underflow[1] == arm_r2_off);

        /* Verify GET_ENTRIES shrinks back to the exact zero-scrubbed ARM32 entry bytes. */
        len = sizeof(entries) + arm_total;
        copy_to_user(base, &entries, sizeof(entries));
        copy_to_user(length, &len, sizeof(len));
        assert(nac_get_table(0, level, IPT_SO_GET_ENTRIES, base, length) == 0);
        assert(!memcmp(page + sizeof(entries), arm_buf, arm_total));

        /* Caller buffer length mismatch must fail with -EINVAL; stale req.size with -EAGAIN. */
        len = sizeof(entries) + arm_total + 8;
        copy_to_user(base, &entries, sizeof(entries));
        copy_to_user(length, &len, sizeof(len));
        assert(nac_get_table(0, level, IPT_SO_GET_ENTRIES, base, length) == -EINVAL);

        entries.size = arm_total + 8;
        len = sizeof(entries) + entries.size;
        copy_to_user(base, &entries, sizeof(entries));
        copy_to_user(length, &len, sizeof(len));
        assert(nac_get_table(0, level, IPT_SO_GET_ENTRIES, base, length) == -EAGAIN);
    }
    netfilter_limit_mode = false;
    copy_mapping = false;
}

int main(void)
{
    test_pcm();
    test_pcm_frames();
    test_i2c();
    test_oob();
    test_gpu();
    test_commands();
    test_unit();
    test_wireless();
    test_unifi();
    test_input();
    test_timer();
    test_ethtool();
    test_mount();
    test_random();
    test_crypt();
    test_ubi();
    test_netfilter();
    for (unsigned i = 0; i < target_fd_max; i++) {
        fd_trans_unregister(i);
    }
    free(target_fd_trans);
}
