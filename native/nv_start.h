#ifndef FLASHBACK_NV_START_H
#define FLASHBACK_NV_START_H
#include "nvEncodeAPI.h"
#include <string.h>

/* Startup only. Keep the layout consistent with src/nv_status.rs. */
typedef struct {
    uint32_t step, codecs, offered, written;
    int32_t count_rc, list_rc;
    char reason[192];
} FbNvStatus;
enum { FB_NV_LOAD=1, FB_NV_SESSION, FB_NV_PRESET, FB_NV_INIT, FB_NV_REGISTER, FB_NV_OUTPUT };

static NVENCSTATUS fb_nv_result(NV_ENCODE_API_FUNCTION_LIST *fn, void *session,
                                FbNvStatus *d, uint32_t step, NVENCSTATUS status) {
    if (status != NV_ENC_SUCCESS) {
        d->step = step;
        if (session && fn->nvEncGetLastErrorString) {
            const char *why = fn->nvEncGetLastErrorString(session);
            size_t i = 0;
            if (why) {
                while (i + 1 < sizeof d->reason && why[i]) {
                    d->reason[i] = why[i];
                    ++i;
                }
                d->reason[i] = '\0';
            }
        }
    }
    return status;
}

/* Enumeration is advisory. Query the size before fetching the list. A
   missing/incomplete list must never veto a working hardware profile. */
static void fb_nv_inventory(NV_ENCODE_API_FUNCTION_LIST *fn, void *session, FbNvStatus *d) {
    GUID ids[32] = {0};
    d->count_rc = d->list_rc = -1;
    if (!fn->nvEncGetEncodeGUIDCount || !fn->nvEncGetEncodeGUIDs) return;
    d->count_rc = (int32_t)fn->nvEncGetEncodeGUIDCount(session, &d->offered);
    if (d->count_rc != NV_ENC_SUCCESS || !d->offered ||
        d->offered > sizeof(ids) / sizeof(ids[0])) return;
    d->list_rc = (int32_t)fn->nvEncGetEncodeGUIDs(session, ids, d->offered, &d->written);
    if (d->list_rc != NV_ENC_SUCCESS || d->written > d->offered) return;
    for (uint32_t i=0; i<d->written; ++i) {
        if (!memcmp(&ids[i], &NV_ENC_CODEC_H264_GUID, sizeof(GUID))) d->codecs |= 1;
        if (!memcmp(&ids[i], &NV_ENC_CODEC_HEVC_GUID, sizeof(GUID))) d->codecs |= 2;
        if (!memcmp(&ids[i], &NV_ENC_CODEC_AV1_GUID, sizeof(GUID))) d->codecs |= 4;
    }
}

static NVENCSTATUS fb_nv_preset(NV_ENCODE_API_FUNCTION_LIST *fn, void *session,
                                GUID codec, GUID preset, NV_ENC_TUNING_INFO tuning, NV_ENC_PRESET_CONFIG *c, FbNvStatus *d) {
    fb_nv_inventory(fn, session, d);
    c->version = NV_ENC_PRESET_CONFIG_VER;
    c->presetCfg.version = NV_ENC_CONFIG_VER;
    NVENCSTATUS rc = fn->nvEncGetEncodePresetConfigEx
        ? fn->nvEncGetEncodePresetConfigEx(session, codec, preset, tuning, c)
        : NV_ENC_ERR_INVALID_VERSION;
    return fb_nv_result(fn, session, d, FB_NV_PRESET, rc);
}
#endif
