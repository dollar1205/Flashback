/* Exercise the production NVENC startup code with simulated SDK callbacks.
   No GPU or vendor library is involved. */
#include "nv_start.h"
#include <assert.h>

typedef struct {
    uint32_t count, written;
    NVENCSTATUS count_rc, list_rc, preset_rc;
    unsigned count_calls, list_calls, preset_calls;
    GUID expected;
    int alternate;
} Driver;
static NVENCSTATUS NVENCAPI count_ids(void *p, uint32_t *count) {
    Driver *d=p;
    assert(!d->count_calls && !d->list_calls);
    ++d->count_calls;
    *count=d->count;
    return d->count_rc;
}
static NVENCSTATUS NVENCAPI write_ids(void *p, GUID *ids, uint32_t capacity, uint32_t *used) {
    Driver *d=p;
    assert(d->count_calls==1 && d->list_calls==0);
    assert(capacity==d->count && capacity>0 && capacity<=32);
    ++d->list_calls;
    if(capacity>=1) ids[0]=NV_ENC_CODEC_HEVC_GUID;
    if(capacity>=2) ids[1]=NV_ENC_CODEC_H264_GUID;
    if(capacity>=3) ids[2]=NV_ENC_CODEC_AV1_GUID;
    *used=d->written;
    return d->list_rc;
}
static NVENCSTATUS NVENCAPI preset(void *p, GUID codec, GUID profile, NV_ENC_TUNING_INFO tuning, NV_ENC_PRESET_CONFIG *c) {
    Driver *d=p;
    assert(!memcmp(&codec,&d->expected,sizeof codec));
    assert(!memcmp(&profile,&NV_ENC_PRESET_P7_GUID,sizeof profile));
    assert(tuning==(d->alternate ? NV_ENC_TUNING_INFO_HIGH_QUALITY : NV_ENC_TUNING_INFO_LOW_LATENCY));
    assert(c->version==NV_ENC_PRESET_CONFIG_VER && c->presetCfg.version==NV_ENC_CONFIG_VER);
    ++d->preset_calls;
    return d->preset_rc;
}
static const char *NVENCAPI reason(void *p) {
    assert(p);
    return "driver rejected profile";
}
static FbNvStatus attempt(Driver d, GUID requested, unsigned expect_list) {
    NV_ENCODE_API_FUNCTION_LIST fn={0};
    fn.nvEncGetEncodeGUIDCount=count_ids;
    fn.nvEncGetEncodeGUIDs=write_ids;
    fn.nvEncGetEncodePresetConfigEx=preset;
    fn.nvEncGetLastErrorString=reason;
    NV_ENC_PRESET_CONFIG conf={0};
    FbNvStatus result={0};
    d.expected=requested;
    NVENCSTATUS rc=fb_nv_preset(&fn,&d,requested,NV_ENC_PRESET_P7_GUID,d.alternate ? NV_ENC_TUNING_INFO_HIGH_QUALITY : NV_ENC_TUNING_INFO_LOW_LATENCY,&conf,&result);
    assert(rc==d.preset_rc && d.preset_calls==1);
    assert(d.count_calls==1 && d.list_calls==expect_list);
    if(rc) {
        assert(result.step==FB_NV_PRESET);
        assert(!strcmp(result.reason,"driver rejected profile"));
    } else assert(!result.reason[0]);
    return result;
}
int main(void) {
    assert(sizeof(FbNvStatus)==216 && sizeof(GUID)==16);
    Driver d={0};
    /* No ids, partial ids, wrong count, query failures must not block H.264. */
    attempt(d,NV_ENC_CODEC_H264_GUID,0);
    d.alternate=1; attempt(d,NV_ENC_CODEC_H264_GUID,0); d.alternate=0;
    d.count=2;
    attempt(d,NV_ENC_CODEC_H264_GUID,1);
    d.written=1;
    assert(attempt(d,NV_ENC_CODEC_H264_GUID,1).codecs==2);
    d.written=33;
    assert(attempt(d,NV_ENC_CODEC_H264_GUID,1).codecs==0);
    d.count=33;
    attempt(d,NV_ENC_CODEC_H264_GUID,0);
    d.count=d.written=2;
    d.count_rc=NV_ENC_ERR_GENERIC;
    attempt(d,NV_ENC_CODEC_H264_GUID,0);
    d.count_rc=NV_ENC_SUCCESS;
    d.list_rc=NV_ENC_ERR_INVALID_PARAM;
    attempt(d,NV_ENC_CODEC_H264_GUID,1);
    d.list_rc=NV_ENC_SUCCESS;
    assert(attempt(d,NV_ENC_CODEC_H264_GUID,1).codecs==3);
    attempt(d,NV_ENC_CODEC_HEVC_GUID,1);
    d.preset_rc=NV_ENC_ERR_UNSUPPORTED_PARAM;
    attempt(d,NV_ENC_CODEC_AV1_GUID,1);
    d.preset_rc=NV_ENC_SUCCESS;
    d.count=d.written=3;
    assert(attempt(d,NV_ENC_CODEC_AV1_GUID,1).codecs==7);
    return 0;
}
