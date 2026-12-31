/* Opt-in B-frame picture-by-picture verification tool: decodes an Annex-B H.264 clip through
 * libvpu.so.4 (strict mode on by default) and writes raw NV12 frames in display order so they
 * can be compared picture by picture against ffmpeg's output. */

#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct { int size; uint32_t phy, cpu, virt; } vpu_mem_desc;
typedef struct {
    int fmt; uint32_t bs_buf; uint32_t pad08; int bs_size;
    int qp, mp4d, reorder, interleave, fileplay, w, h, avcext, dyn, off, mjpg;
    uint32_t ps_buf; int ps_size; int mp4c, maptype, t2l, bsmode, jpgline;
} DecOpenParam;
typedef struct {
    int strideY, strideC, myIndex;
    uint32_t bufY, bufCb, bufCr, bufMvCol;
} FrameBuffer;
typedef struct {
    uint32_t slice_buf; int slice_size;
    uint32_t vp8_buf; int vp8_size;
    int mbx, mby, mbnum;
} DecBufInfo;

int main(int argc, char** argv) {
    if (argc < 4) {
        fprintf(stderr, "usage: %s <libvpu.so> <in.h264> <out.nv12>\n", argv[0]);
        return 2;
    }
    void* lib = dlopen(argv[1], RTLD_NOW);
    if (!lib) { fprintf(stderr, "dlopen failed: %s\n", dlerror()); return 1; }

    int (*vpu_Init)(void*) = dlsym(lib, "vpu_Init");
    void (*vpu_UnInit)(void) = dlsym(lib, "vpu_UnInit");
    int (*IOGetPhyMem)(vpu_mem_desc*) = dlsym(lib, "IOGetPhyMem");
    int (*IOGetVirtMem)(vpu_mem_desc*) = dlsym(lib, "IOGetVirtMem");
    int (*IOFreeVirtMem)(vpu_mem_desc*) = dlsym(lib, "IOFreeVirtMem");
    int (*IOFreePhyMem)(vpu_mem_desc*) = dlsym(lib, "IOFreePhyMem");
    int (*vpu_DecOpen)(void**, const DecOpenParam*) = dlsym(lib, "vpu_DecOpen");
    int (*vpu_DecClose)(void*) = dlsym(lib, "vpu_DecClose");
    int (*vpu_DecSetEscSeqInit)(void*, int) = dlsym(lib, "vpu_DecSetEscSeqInit");
    int (*vpu_DecGetInitialInfo)(void*, void*) = dlsym(lib, "vpu_DecGetInitialInfo");
    int (*vpu_DecRegisterFrameBuffer)(void*, FrameBuffer*, int, int, DecBufInfo*) = dlsym(lib, "vpu_DecRegisterFrameBuffer");
    int (*vpu_DecGetBitstreamBuffer)(void*, uint32_t*, uint32_t*, uint32_t*) = dlsym(lib, "vpu_DecGetBitstreamBuffer");
    int (*vpu_DecUpdateBitstreamBuffer)(void*, int) = dlsym(lib, "vpu_DecUpdateBitstreamBuffer");
    int (*vpu_DecStartOneFrame)(void*, void*) = dlsym(lib, "vpu_DecStartOneFrame");
    int (*vpu_WaitForInt)(int) = dlsym(lib, "vpu_WaitForInt");
    int (*vpu_IsBusy)(void) = dlsym(lib, "vpu_IsBusy");
    int (*vpu_DecGetOutputInfo)(void*, void*) = dlsym(lib, "vpu_DecGetOutputInfo");
    int (*vpu_DecClrDispFlag)(void*, int) = dlsym(lib, "vpu_DecClrDispFlag");

    FILE* fin = fopen(argv[2], "rb");
    if (!fin) { perror("fopen in"); return 1; }
    fseek(fin, 0, SEEK_END); long sz = ftell(fin); fseek(fin, 0, SEEK_SET);
    uint8_t* data = malloc(sz);
    if (!data || fread(data, 1, sz, fin) != (size_t)sz) return 1;
    fclose(fin);

    size_t* nals = malloc(sizeof(size_t) * 4096);
    int n_nals = 0;
    for (long i = 0; i + 3 < sz && n_nals < 4095; ) {
        if (i + 4 <= sz && data[i]==0 && data[i+1]==0 && data[i+2]==0 && data[i+3]==1) { nals[n_nals++] = i; i += 4; }
        else if (data[i]==0 && data[i+1]==0 && data[i+2]==1) { nals[n_nals++] = i; i += 3; }
        else i++;
    }
    nals[n_nals] = sz;
    size_t* au_s = malloc(sizeof(size_t) * 2048);
    size_t* au_e = malloc(sizeof(size_t) * 2048);
    int n_aus = 0;
    size_t cur = 0; int have_vcl = 0;
    for (int k = 0; k < n_nals; ++k) {
        size_t pos = nals[k];
        size_t sc = (pos + 4 <= (size_t)sz && data[pos + 2] == 0) ? 4 : 3;
        uint8_t nt = data[pos + sc] & 0x1f;
        int vcl = (nt == 1 || nt == 5);
        int first_mb_zero = vcl && (pos + sc + 1 < (size_t)sz) && ((data[pos + sc + 1] & 0x80) != 0);
        if (have_vcl && (nt == 7 || nt == 8 || nt == 9 || nt == 6 || first_mb_zero)) {
            au_s[n_aus] = cur; au_e[n_aus] = pos; n_aus++;
            cur = pos; have_vcl = 0;
        }
        if (vcl) have_vcl = 1;
    }
    if (cur < (size_t)sz) { au_s[n_aus] = cur; au_e[n_aus] = sz; n_aus++; }

    if (vpu_Init(NULL) != 0) { fprintf(stderr, "vpu_Init failed\n"); return 1; }
    vpu_mem_desc bs = {512*1024,0,0,0}, ps = {0x17e800,0,0,0}, sl = {0x17e800,0,0,0};
    IOGetPhyMem(&bs); IOGetVirtMem(&bs);
    IOGetPhyMem(&ps); IOGetPhyMem(&sl);

    DecOpenParam op; memset(&op, 0, sizeof(op));
    op.fmt = 2; op.bs_buf = bs.phy; op.bs_size = bs.size;
    op.reorder = 1; op.interleave = 1; op.w = 320; op.h = 176;
    op.ps_buf = ps.phy; op.ps_size = ps.size; op.bsmode = 1;

    void* h = NULL;
    if (vpu_DecOpen(&h, &op) != 0) return 1;

    uint32_t rd, wr, sp;
    vpu_DecGetBitstreamBuffer(h, &rd, &wr, &sp);
    size_t len0 = au_e[0] - au_s[0];
    memcpy((void*)(uintptr_t)(bs.virt + (wr - bs.phy)), data + au_s[0], len0);
    vpu_DecUpdateBitstreamBuffer(h, (int)len0);

    uint8_t init_info[208]; memset(init_info, 0, sizeof(init_info));
    vpu_DecSetEscSeqInit(h, 1);
    if (vpu_DecGetInitialInfo(h, init_info) != 0) return 1;
    vpu_DecSetEscSeqInit(h, 0);

    int w = *(int*)(init_info + 0), hh = *(int*)(init_info + 4), min_fb = *(int*)(init_info + 0x34);
    int n_fb = min_fb + 6;
    int y_sz = w * hh;
    vpu_mem_desc yuv[24], mv[24];
    FrameBuffer fbs[24];
    for (int i = 0; i < n_fb; ++i) {
        yuv[i].size = y_sz * 3 / 2; IOGetPhyMem(&yuv[i]); IOGetVirtMem(&yuv[i]);
        mv[i].size = y_sz / 4; IOGetPhyMem(&mv[i]);
        fbs[i].strideY = w; fbs[i].strideC = w; fbs[i].myIndex = i;
        fbs[i].bufY = yuv[i].phy; fbs[i].bufCb = yuv[i].phy + y_sz; fbs[i].bufCr = 0; fbs[i].bufMvCol = mv[i].phy;
    }
    DecBufInfo bi; memset(&bi, 0, sizeof(bi));
    bi.slice_buf = sl.phy; bi.slice_size = sl.size;
    if (vpu_DecRegisterFrameBuffer(h, fbs, n_fb, w, &bi) != 0) return 1;
    for (int i = 0; i < n_fb; ++i) vpu_DecClrDispFlag(h, i);

    FILE* fout = fopen(argv[3], "wb");
    if (!fout) { perror("fopen out"); return 1; }

    uint8_t dec_param[52]; memset(dec_param, 0, sizeof(dec_param));
    uint8_t out_info[384];
    int frames = 0;
    for (int i = 0; i < n_aus + 16; ++i) {
        if (i > 0 && i < n_aus) {
            vpu_DecGetBitstreamBuffer(h, &rd, &wr, &sp);
            size_t len = au_e[i] - au_s[i];
            size_t off = wr - bs.phy;
            size_t first = (bs.size - off < len) ? (bs.size - off) : len;
            memcpy((void*)(uintptr_t)(bs.virt + off), data + au_s[i], first);
            if (first < len) memcpy((void*)(uintptr_t)bs.virt, data + au_s[i] + first, len - first);
            vpu_DecUpdateBitstreamBuffer(h, (int)len);
        } else if (i == n_aus) {
            vpu_DecUpdateBitstreamBuffer(h, 0);
        }
        if (vpu_DecStartOneFrame(h, dec_param) != 0) return 1;
        while (vpu_IsBusy()) vpu_WaitForInt(200);
        if (vpu_DecGetOutputInfo(h, out_info) != 0) return 1;
        int disp = *(int*)(out_info + 0);
        int dec_ok = *(int*)(out_info + 0x38);
        int err_mbs = *(int*)(out_info + 0x18);
        if (dec_ok != 1 || err_mbs != 0) {
            fprintf(stderr, "frame %d decode error: dec_ok=%d err_mbs=%d\n", i, dec_ok, err_mbs);
            return 1;
        }
        if (disp >= 0) {
            fwrite((const void*)(uintptr_t)yuv[disp].virt, 1, y_sz * 3 / 2, fout);
            vpu_DecClrDispFlag(h, disp);
            frames++;
        } else if (disp == -1 && i >= n_aus) {
            break;
        }
    }
    fclose(fout);
    vpu_DecClose(h);
    for (int i = 0; i < n_fb; ++i) { IOFreeVirtMem(&yuv[i]); IOFreePhyMem(&yuv[i]); IOFreePhyMem(&mv[i]); }
    IOFreeVirtMem(&bs); IOFreePhyMem(&bs); IOFreePhyMem(&ps); IOFreePhyMem(&sl);
    vpu_UnInit();
    free(au_s); free(au_e); free(nals); free(data);
    printf("dump_nv12: %d frames (%dx%d)\n", frames, w, hh);
    return frames > 0 ? 0 : 1;
}
