// Thin adapter to NVIDIA's versioned C ABI (including C bitfields).
// All COM objects and the encoder are confined to the capture thread.
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <d3d11.h>
#include <d3dcompiler.h>
#include "nv_start.h"

#define DROP(p) do { if(p) { IUnknown_Release((IUnknown*)(p)); (p)=NULL; } }while(0)
#define HR(call) do { HRESULT result_=(call); if(FAILED(result_))return (int)result_; }while(0)
#include "motion.h"

typedef struct Hardware Hardware;
int hw_open(Hardware**,ID3D11Device*,ID3D11Texture2D*,unsigned,unsigned,unsigned,unsigned,unsigned,unsigned,unsigned,unsigned);
void hw_close(Hardware*);
void hw_release(Hardware*);
int hw_encode(Hardware*,uint64_t,int,uint8_t**,uint32_t*);
#define ASYNC_SLOTS 4
typedef struct {
    ID3D11Texture2D *texture;
    void *registered,*mapped,*bitstream;
    HANDLE event;
    unsigned registered_event,submitted,ready,locked;
} AsyncSlot;
typedef struct {
    Hardware *hw;
    HMODULE library;
    NV_ENCODE_API_FUNCTION_LIST fn;
    void *session, *registered, *bitstream, *mapped;
    ID3D11Device *dev;
    ID3D11DeviceContext *ctx;
    ID3D11Texture2D *target,*stage;
    ID3D11ShaderResourceView *srv,*cursor;
    ID3D11Buffer *view;
    unsigned cursor_w,cursor_h,masked;
    ID3D11RenderTargetView *rtv;
    ID3D11SamplerState *sampler;
    ID3D11VertexShader *vs;
    ID3D11PixelShader *ps;
    unsigned w,h,sw,sh,locked;
    uint32_t pictures;
    Motion motion;
    int motion_failed;
    unsigned async_mode,head,count;
    AsyncSlot slots[ASYNC_SLOTS];
} Engine;

#define NV(call) do { NVENCSTATUS status_=e->fn.call; if(status_!=NV_ENC_SUCCESS)return (int)status_; }while(0)
void fb_close(Engine *e){
    if(!e)return;
    if(e->hw)hw_close(e->hw);
    if(e->session){
        int complete=1;
        if(e->async_mode){
            for(unsigned i=0;i<ASYNC_SLOTS;i++){
                AsyncSlot *s=&e->slots[i];
                if(s->submitted&&!s->ready&&WaitForSingleObject(s->event,2000)!=WAIT_OBJECT_0){complete=0;break;}
            }
            if(complete){
                for(unsigned i=0;i<ASYNC_SLOTS;i++){
                    AsyncSlot *s=&e->slots[i];
                    if(s->locked)e->fn.nvEncUnlockBitstream(e->session,s->bitstream);
                    if(s->mapped)e->fn.nvEncUnmapInputResource(e->session,s->mapped);
                    if(s->registered)e->fn.nvEncUnregisterResource(e->session,s->registered);
                    if(s->bitstream)e->fn.nvEncDestroyBitstreamBuffer(e->session,s->bitstream);
                    if(s->registered_event){
                        NV_ENC_EVENT_PARAMS ev={0};ev.version=NV_ENC_EVENT_PARAMS_VER;ev.completionEvent=s->event;
                        e->fn.nvEncUnregisterAsyncEvent(e->session,&ev);
                    }
                }
            }
        }
        if(e->locked)e->fn.nvEncUnlockBitstream(e->session,e->bitstream);
        if(e->mapped)e->fn.nvEncUnmapInputResource(e->session,e->mapped);
        if(e->registered)e->fn.nvEncUnregisterResource(e->session,e->registered);
        if(e->bitstream)e->fn.nvEncDestroyBitstreamBuffer(e->session,e->bitstream);
        e->fn.nvEncDestroyEncoder(e->session);
    }
    for(unsigned i=0;i<ASYNC_SLOTS;i++){
        AsyncSlot *s=&e->slots[i];
        if(s->event)CloseHandle(s->event);
        DROP(s->texture);
    }
    if(e->library)FreeLibrary(e->library);
    if(e->ctx)ID3D11DeviceContext_ClearState(e->ctx);
    motion_close(&e->motion);
    DROP(e->cursor);DROP(e->view);DROP(e->srv);DROP(e->rtv);DROP(e->target);DROP(e->stage);DROP(e->sampler);DROP(e->ps);DROP(e->vs);
    DROP(e->ctx);DROP(e->dev);
    free(e);
}
typedef NVENCSTATUS (NVENCAPI *CreateApi)(NV_ENCODE_API_FUNCTION_LIST *);
int fb_init(Engine **out,ID3D11Device *device,unsigned w,unsigned h,unsigned fps,unsigned bitrate,unsigned profile,unsigned gop,int hevc,unsigned vendor,unsigned compatible,unsigned async_requested,unsigned vbr,FbNvStatus *diag){
    Engine *e=calloc(1,sizeof(*e));
    *out=e;
    if(!e)return -1;
    e->w=w;e->h=h;e->dev=device;
    ID3D11Device_AddRef(device);
    ID3D11Device_GetImmediateContext(device,&e->ctx);
    D3D11_TEXTURE2D_DESC td={0};td.Width=w;td.Height=h;td.MipLevels=1;td.ArraySize=1;
    td.Format=DXGI_FORMAT_B8G8R8A8_UNORM;td.SampleDesc.Count=1;td.Usage=D3D11_USAGE_DEFAULT;
    td.BindFlags=D3D11_BIND_RENDER_TARGET|D3D11_BIND_SHADER_RESOURCE;
    HR(ID3D11Device_CreateTexture2D(device,&td,NULL,&e->target));
    if(vendor!=0x10de)return hw_open(&e->hw,device,e->target,vendor,hevc,w,h,fps,bitrate,gop*fps,profile);
    diag->step=FB_NV_LOAD;
    e->library=LoadLibraryExW(L"nvEncodeAPI64.dll",NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    if(!e->library)return -2;
    CreateApi load=(CreateApi)(void*)GetProcAddress(e->library,"NvEncodeAPICreateInstance");
    if(!load)return -3;
    e->fn.version=NV_ENCODE_API_FUNCTION_LIST_VER;
    int rc=(int)load(&e->fn);
    if(rc)return rc;
    NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS open={0};
    open.version=NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS_VER;
    open.deviceType=NV_ENC_DEVICE_TYPE_DIRECTX;open.device=device;open.apiVersion=NVENCAPI_VERSION;
    diag->step=FB_NV_SESSION;
    NV(nvEncOpenEncodeSessionEx(&open,&e->session));
    GUID presets[]={NV_ENC_PRESET_P1_GUID,NV_ENC_PRESET_P2_GUID,NV_ENC_PRESET_P3_GUID,
        NV_ENC_PRESET_P4_GUID,NV_ENC_PRESET_P5_GUID,NV_ENC_PRESET_P6_GUID,NV_ENC_PRESET_P7_GUID};
    if(profile<1||profile>7)return -4;
    GUID codec=hevc==2?NV_ENC_CODEC_AV1_GUID:hevc?NV_ENC_CODEC_HEVC_GUID:NV_ENC_CODEC_H264_GUID;
    GUID preset=presets[profile-1];
    NV_ENC_PRESET_CONFIG c={0};
    NV_ENC_TUNING_INFO tuning=compatible ? NV_ENC_TUNING_INFO_HIGH_QUALITY : NV_ENC_TUNING_INFO_LOW_LATENCY;
    rc=(int)fb_nv_preset(&e->fn,e->session,codec,preset,tuning,&c,diag);
    if(rc)return rc;
    NV_ENC_CONFIG *cfg=&c.presetCfg;
    cfg->version=NV_ENC_CONFIG_VER;
    cfg->gopLength=fps*gop;cfg->frameIntervalP=1;
    cfg->rcParams.rateControlMode=vbr?NV_ENC_PARAMS_RC_VBR:NV_ENC_PARAMS_RC_CBR;
    cfg->rcParams.averageBitRate=vbr?bitrate/10*7:bitrate;cfg->rcParams.maxBitRate=bitrate;
    cfg->rcParams.vbvBufferSize=bitrate;cfg->rcParams.vbvInitialDelay=bitrate/2;
    cfg->rcParams.enableLookahead=0;cfg->rcParams.lookaheadDepth=0;
    cfg->rcParams.enableTemporalAQ=0;cfg->rcParams.zeroReorderDelay=1;
    cfg->rcParams.multiPass=NV_ENC_MULTI_PASS_DISABLED;
    if(compatible){
        cfg->rcParams.enableAQ=0;
        cfg->rcParams.enableLookahead=0;
        cfg->rcParams.disableIadapt=0;
        cfg->rcParams.disableBadapt=0;
        cfg->rcParams.vbvBufferSize=cfg->rcParams.vbvInitialDelay=0;
    }
    if(hevc==2){
        cfg->profileGUID=NV_ENC_AV1_PROFILE_MAIN_GUID;
        NV_ENC_CONFIG_AV1 *p=&cfg->encodeCodecConfig.av1Config;
        p->idrPeriod=fps*gop;p->repeatSeqHdr=1;p->disableSeqHdr=0;
        p->outputAnnexBFormat=0;p->chromaFormatIDC=1;
        p->inputPixelBitDepthMinus8=p->pixelBitDepthMinus8=0;
    }else if(hevc){
        cfg->profileGUID=NV_ENC_HEVC_PROFILE_MAIN_GUID;
        NV_ENC_CONFIG_HEVC *p=&cfg->encodeCodecConfig.hevcConfig;
        p->idrPeriod=fps*gop;p->repeatSPSPPS=1;p->disableSPSPPS=0;
        p->useBFramesAsRef=NV_ENC_BFRAME_REF_MODE_DISABLED;p->enableIntraRefresh=0;
    }else{
        cfg->profileGUID=NV_ENC_H264_PROFILE_HIGH_GUID;
        NV_ENC_CONFIG_H264 *p=&cfg->encodeCodecConfig.h264Config;
        p->idrPeriod=fps*gop;p->repeatSPSPPS=1;p->disableSPSPPS=0;
        p->useBFramesAsRef=NV_ENC_BFRAME_REF_MODE_DISABLED;p->enableIntraRefresh=0;
    }
    NV_ENC_INITIALIZE_PARAMS init={0};
    init.version=NV_ENC_INITIALIZE_PARAMS_VER;init.encodeGUID=codec;init.presetGUID=preset;
    init.tuningInfo=tuning;
    init.encodeWidth=init.darWidth=init.maxEncodeWidth=w;
    init.encodeHeight=init.darHeight=init.maxEncodeHeight=h;
    if(async_requested && e->fn.nvEncGetEncodeCaps && e->fn.nvEncRegisterAsyncEvent && e->fn.nvEncUnregisterAsyncEvent){
        NV_ENC_CAPS_PARAM caps={0};caps.version=NV_ENC_CAPS_PARAM_VER;caps.capsToQuery=NV_ENC_CAPS_ASYNC_ENCODE_SUPPORT;
        int available=0;
        if(e->fn.nvEncGetEncodeCaps(e->session,codec,&caps,&available)==NV_ENC_SUCCESS&&available){
            init.enableEncodeAsync=1;e->async_mode=1;
        }
    }
    init.frameRateNum=fps;init.frameRateDen=1;init.enablePTD=1;init.encodeConfig=cfg;
#define START_NV(where,call) do { \
    NVENCSTATUS st_=fb_nv_result(&e->fn,e->session,diag,where,e->fn.call); \
    if(st_!=NV_ENC_SUCCESS)return (int)st_; \
} while(0)
    START_NV(FB_NV_INIT,nvEncInitializeEncoder(e->session,&init));
    if(e->async_mode){
        // The capture scratch texture stays independent of four in-flight
        // input textures. No CPU readback or allocation in the frame path.
        for(unsigned i=0;i<ASYNC_SLOTS;i++){
            AsyncSlot *s=&e->slots[i];
            HR(ID3D11Device_CreateTexture2D(device,&td,NULL,&s->texture));
            NV_ENC_REGISTER_RESOURCE rr={0};rr.version=NV_ENC_REGISTER_RESOURCE_VER;
            rr.resourceType=NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;rr.width=w;rr.height=h;
            rr.resourceToRegister=s->texture;rr.bufferFormat=NV_ENC_BUFFER_FORMAT_ARGB;rr.bufferUsage=NV_ENC_INPUT_IMAGE;
            START_NV(FB_NV_REGISTER,nvEncRegisterResource(e->session,&rr));s->registered=rr.registeredResource;
            NV_ENC_CREATE_BITSTREAM_BUFFER bs={0};bs.version=NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
            START_NV(FB_NV_OUTPUT,nvEncCreateBitstreamBuffer(e->session,&bs));s->bitstream=bs.bitstreamBuffer;
            s->event=CreateEventW(NULL,FALSE,FALSE,NULL);if(!s->event)return -6;
            NV_ENC_EVENT_PARAMS ev={0};ev.version=NV_ENC_EVENT_PARAMS_VER;ev.completionEvent=s->event;
            START_NV(FB_NV_OUTPUT,nvEncRegisterAsyncEvent(e->session,&ev));s->registered_event=1;
        }
        return 0;
    }
    NV_ENC_REGISTER_RESOURCE rr={0};
    rr.version=NV_ENC_REGISTER_RESOURCE_VER;rr.resourceType=NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
    rr.width=w;rr.height=h;rr.resourceToRegister=e->target;rr.bufferFormat=NV_ENC_BUFFER_FORMAT_ARGB;rr.bufferUsage=NV_ENC_INPUT_IMAGE;
    START_NV(FB_NV_REGISTER,nvEncRegisterResource(e->session,&rr));e->registered=rr.registeredResource;
    NV_ENC_CREATE_BITSTREAM_BUFFER buf={0};buf.version=NV_ENC_CREATE_BITSTREAM_BUFFER_VER;
    START_NV(FB_NV_OUTPUT,nvEncCreateBitstreamBuffer(e->session,&buf));e->bitstream=buf.bitstreamBuffer;
#undef START_NV
    return 0;
}
// The DXGI desktop can supply its pointer independently. Only upload a new
// small texture when the driver changes its shape, not on every pointer move.
int fb_pointer(Engine *e,unsigned w,unsigned h,unsigned masked,const uint8_t *pixels){
    if(!w||!h||!pixels||w>1024||h>1024)return -5;
    D3D11_TEXTURE2D_DESC desc={0};
    desc.Width=w;desc.Height=h;desc.ArraySize=desc.MipLevels=desc.SampleDesc.Count=1;
    desc.Format=DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.Usage=D3D11_USAGE_IMMUTABLE;
    desc.BindFlags=D3D11_BIND_SHADER_RESOURCE;
    D3D11_SUBRESOURCE_DATA data={pixels,w*4,0};
    ID3D11Texture2D *tex=NULL;
    HR(ID3D11Device_CreateTexture2D(e->dev,&desc,&data,&tex));
    ID3D11ShaderResourceView *view=NULL;
    HRESULT res=ID3D11Device_CreateShaderResourceView(e->dev,(ID3D11Resource*)tex,NULL,&view);
    DROP(tex);if(FAILED(res))return (int)res;
    DROP(e->cursor);e->cursor=view;
    e->cursor_w=w;e->cursor_h=h;e->masked=masked;
    return 0;
}
static int init_scaler(Engine *e){
    static const char shader[]=
    "struct O{float4 p:SV_POSITION;float2 uv:TEXCOORD0;};"
    "O vs(uint i:SV_VertexID){O o;o.uv=float2((i<<1)&2,i&2);"
    "o.p=float4(o.uv*float2(2,-2)+float2(-1,1),0,1);return o;}"
    "Texture2D tex:register(t0);Texture2D ptrImage:register(t1);SamplerState smp:register(s0);"
    "cbuffer ViewParams:register(b0){int4 pointerBox;int4 frameInfo;};"
    "float4 ps(O v):SV_Target{"
    " float2 uv=v.uv;"
    " if(frameInfo.z==2)uv=float2(v.uv.y,1.0-v.uv.x);"
    " if(frameInfo.z==3)uv=1.0-v.uv;"
    " if(frameInfo.z==4)uv=float2(1.0-v.uv.y,v.uv.x);"
    " float3 col=tex.Sample(smp,uv).rgb;"
    " int2 px=int2(v.uv*float2(frameInfo.xy))-pointerBox.xy;"
    " if(all(px>=0)&&all(px<pointerBox.zw)){"
    "   float4 cur=ptrImage.Load(int3(px,0));"
    "   if(frameInfo.w!=0){"
    "     uint3 dest=uint3(round(saturate(col)*255.0));"
    "     uint3 mask=uint3(round(cur.rgb*255.0));"
    "     col=cur.a>0.5?float3(dest^mask)/255.0:cur.rgb;"
    "   }else col=lerp(col,cur.rgb,cur.a);"
    " }return float4(col,1);}";
    D3D11_BUFFER_DESC bd={0};bd.ByteWidth=32;bd.BindFlags=D3D11_BIND_CONSTANT_BUFFER;
    bd.Usage=D3D11_USAGE_DEFAULT;
    HR(ID3D11Device_CreateBuffer(e->dev,&bd,NULL,&e->view));
    ID3DBlob *code=NULL;
    HR(D3DCompile(shader,sizeof(shader)-1,NULL,NULL,NULL,"vs","vs_4_0",0,0,&code,NULL));
    HRESULT res=ID3D11Device_CreateVertexShader(e->dev,ID3D10Blob_GetBufferPointer(code),ID3D10Blob_GetBufferSize(code),NULL,&e->vs);
    DROP(code);if(FAILED(res))return (int)res;
    HR(D3DCompile(shader,sizeof(shader)-1,NULL,NULL,NULL,"ps","ps_4_0",0,0,&code,NULL));
    res=ID3D11Device_CreatePixelShader(e->dev,ID3D10Blob_GetBufferPointer(code),ID3D10Blob_GetBufferSize(code),NULL,&e->ps);
    DROP(code);if(FAILED(res))return (int)res;
    D3D11_SAMPLER_DESC sd={0};sd.Filter=D3D11_FILTER_MIN_MAG_MIP_LINEAR;
    sd.AddressU=sd.AddressV=sd.AddressW=D3D11_TEXTURE_ADDRESS_CLAMP;sd.MaxLOD=D3D11_FLOAT32_MAX;
    sd.ComparisonFunc=D3D11_COMPARISON_NEVER;sd.MaxAnisotropy=1;
    HR(ID3D11Device_CreateSamplerState(e->dev,&sd,&e->sampler));
    HR(ID3D11Device_CreateRenderTargetView(e->dev,(ID3D11Resource*)e->target,NULL,&e->rtv));
    return 0;
}
int fb_copy(Engine *e,ID3D11Texture2D *src,int x,int y,int show,int rotation){
    D3D11_TEXTURE2D_DESC td;
    ID3D11Texture2D_GetDesc(src,&td);
    unsigned sw=td.Width,sh=td.Height;
    if(!sw||!sh)return -5;
    ID3D11DeviceContext *c=e->ctx;
    show=show&&e->cursor;
    if(!show&&rotation<=1&&sw==e->w&&sh==e->h){
        ID3D11DeviceContext_CopyResource(c,(ID3D11Resource*)e->target,(ID3D11Resource*)src);
        return 0;
    }
    if(!e->vs){int r=init_scaler(e);if(r)return r;}
    if(sw!=e->sw||sh!=e->sh){
        DROP(e->srv);DROP(e->stage);
        td.Usage=D3D11_USAGE_DEFAULT;td.BindFlags=D3D11_BIND_SHADER_RESOURCE;td.CPUAccessFlags=td.MiscFlags=0;
        HR(ID3D11Device_CreateTexture2D(e->dev,&td,NULL,&e->stage));
        HR(ID3D11Device_CreateShaderResourceView(e->dev,(ID3D11Resource*)e->stage,NULL,&e->srv));
        e->sw=sw;e->sh=sh;
    }
    ID3D11DeviceContext_CopyResource(c,(ID3D11Resource*)e->stage,(ID3D11Resource*)src);
    if(rotation==2||rotation==4){unsigned tmp=sw;sw=sh;sh=tmp;}
    int params[8]={x,y,show?(int)e->cursor_w:0,show?(int)e->cursor_h:0,(int)sw,(int)sh,rotation,(int)e->masked};
    ID3D11DeviceContext_UpdateSubresource(c,(ID3D11Resource*)e->view,0,NULL,params,0,0);
    ID3D11DeviceContext_PSSetConstantBuffers(c,0,1,&e->view);
    float sx=(float)e->w/sw,sy=(float)e->h/sh,s=sx<sy?sx:sy;
    D3D11_VIEWPORT vp={((float)e->w-sw*s)/2,((float)e->h-sh*s)/2,sw*s,sh*s,0,1};
    float black[4]={0,0,0,1};
    if(vp.Width<(float)e->w||vp.Height<(float)e->h) ID3D11DeviceContext_ClearRenderTargetView(c,e->rtv,black);
    ID3D11DeviceContext_RSSetViewports(c,1,&vp);
    ID3D11DeviceContext_OMSetRenderTargets(c,1,&e->rtv,NULL);
    ID3D11DeviceContext_IASetPrimitiveTopology(c,D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    ID3D11DeviceContext_VSSetShader(c,e->vs,NULL,0);
    ID3D11DeviceContext_PSSetShader(c,e->ps,NULL,0);
    ID3D11DeviceContext_PSSetSamplers(c,0,1,&e->sampler);
    ID3D11ShaderResourceView *textures[2]={e->srv,show?e->cursor:NULL};
    ID3D11DeviceContext_PSSetShaderResources(c,0,2,textures);
    ID3D11DeviceContext_Draw(c,3,0);
    ID3D11ShaderResourceView *empty[2]={NULL,NULL};
    ID3D11DeviceContext_PSSetShaderResources(c,0,2,empty);
    ID3D11DeviceContext_OMSetRenderTargets(c,0,NULL,NULL);
    return 0;
}
int fb_motion(Engine *e,int fresh,int enabled){
    if(!enabled){motion_close(&e->motion);e->motion_failed=0;return -2;}
    if(e->motion_failed)return -1;
    if(!e->motion.shader){
        if(!fresh)return -2;
        if(motion_init(&e->motion,e->dev,e->target)){
            motion_close(&e->motion);e->motion_failed=1;return -1;
        }
    }
    int r=motion_tick(&e->motion,e->ctx,fresh,0);
    if(r==-3){motion_close(&e->motion);e->motion_failed=1;return -1;}
    return r;
}
// Native WARP test uses the same compute and readback path.
int fb_motion_test(ID3D11Device *d){
    ID3D11DeviceContext *c=NULL;ID3D11Device_GetImmediateContext(d,&c);
    Motion m={0};ID3D11Texture2D *t=NULL;ID3D11RenderTargetView *v=NULL;
    D3D11_TEXTURE2D_DESC desc={0};desc.Width=320;desc.Height=192;desc.MipLevels=desc.ArraySize=1;
    desc.Format=DXGI_FORMAT_B8G8R8A8_UNORM;desc.SampleDesc.Count=1;desc.BindFlags=D3D11_BIND_RENDER_TARGET|D3D11_BIND_SHADER_RESOURCE;
    int ok=0;
    if(FAILED(ID3D11Device_CreateTexture2D(d,&desc,NULL,&t)))goto done;
    if(FAILED(ID3D11Device_CreateRenderTargetView(d,(ID3D11Resource*)t,NULL,&v)))goto done;
    if(motion_init(&m,d,t))goto done;
    float black[4]={0,0,0,1},white[4]={1,1,1,1};
    ID3D11DeviceContext_ClearRenderTargetView(c,v,black);
    motion_tick(&m,c,1,1);motion_tick(&m,c,0,1);
    motion_tick(&m,c,1,1);if(motion_tick(&m,c,0,1)!=0)goto done;
    ID3D11DeviceContext_ClearRenderTargetView(c,v,white);
    motion_tick(&m,c,1,1);if(motion_tick(&m,c,0,1)!=15360)goto done;
    ok=1;
done:
    motion_close(&m);DROP(v);DROP(t);DROP(c);return ok;
}
int fb_encode(Engine *e,uint64_t index,int force,uint8_t **data,uint32_t *len){
    if(e->hw)return hw_encode(e->hw,index,force,data,len);
    NV_ENC_MAP_INPUT_RESOURCE map={0};map.version=NV_ENC_MAP_INPUT_RESOURCE_VER;map.registeredResource=e->registered;
    NV(nvEncMapInputResource(e->session,&map));e->mapped=map.mappedResource;
    NV_ENC_PIC_PARAMS p={0};p.version=NV_ENC_PIC_PARAMS_VER;
    p.inputBuffer=e->mapped;p.inputWidth=e->w;p.inputHeight=e->h;
    p.bufferFmt=map.mappedBufferFmt;p.pictureStruct=NV_ENC_PIC_STRUCT_FRAME;
    p.outputBitstream=e->bitstream;p.inputTimeStamp=index;p.frameIdx=e->pictures++;
    if(force)p.encodePicFlags=NV_ENC_PIC_FLAG_FORCEIDR|NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
    NV(nvEncEncodePicture(e->session,&p));
    NV_ENC_LOCK_BITSTREAM bs={0};bs.version=NV_ENC_LOCK_BITSTREAM_VER;bs.outputBitstream=e->bitstream;
    NV(nvEncLockBitstream(e->session,&bs));e->locked=1;
    *data=bs.bitstreamBufferPtr;*len=bs.bitstreamSizeInBytes;
    return 0;
}
int fb_release(Engine *e){
    if(e->hw){hw_release(e->hw);return 0;}
    NV(nvEncUnlockBitstream(e->session,e->bitstream));e->locked=0;
    NV(nvEncUnmapInputResource(e->session,e->mapped));e->mapped=NULL;
    return 0;
}

// The capture thread owns DXGI and NVENC to avoid concurrent access to the
// D3D11 immediate context. Completion events are polled without waiting in the
// regular frame loop; explicit clip/record boundaries drain the FIFO.
int fb_async_enabled(Engine *e){return e->async_mode!=0;}
int fb_async_submit(Engine *e,uint64_t index,int force){
    if(!e->async_mode)return -2200;
    if(e->count==ASYNC_SLOTS)return 1;
    AsyncSlot *s=&e->slots[(e->head+e->count)%ASYNC_SLOTS];
    ID3D11DeviceContext_CopyResource(e->ctx,(ID3D11Resource*)s->texture,(ID3D11Resource*)e->target);
    NV_ENC_MAP_INPUT_RESOURCE map={0};map.version=NV_ENC_MAP_INPUT_RESOURCE_VER;map.registeredResource=s->registered;
    NVENCSTATUS r=e->fn.nvEncMapInputResource(e->session,&map);
    if(r!=NV_ENC_SUCCESS)return -2200-r;
    s->mapped=map.mappedResource;
    NV_ENC_PIC_PARAMS p={0};p.version=NV_ENC_PIC_PARAMS_VER;
    p.inputBuffer=s->mapped;p.inputWidth=e->w;p.inputHeight=e->h;p.bufferFmt=map.mappedBufferFmt;
    p.pictureStruct=NV_ENC_PIC_STRUCT_FRAME;p.outputBitstream=s->bitstream;p.inputTimeStamp=index;
    p.frameIdx=e->pictures;p.completionEvent=s->event;
    if(force)p.encodePicFlags=NV_ENC_PIC_FLAG_FORCEIDR|NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
    r=e->fn.nvEncEncodePicture(e->session,&p);
    if(r!=NV_ENC_SUCCESS&&r!=NV_ENC_ERR_NEED_MORE_INPUT){
        e->fn.nvEncUnmapInputResource(e->session,s->mapped);s->mapped=NULL;
        if(r==NV_ENC_ERR_ENCODER_BUSY)return 1;
        return -2200-r;
    }
    e->pictures++;s->submitted=1;s->ready=0;e->count++;return 0;
}
int fb_async_read(Engine *e,unsigned wait,uint8_t **data,uint32_t *len){
    if(!e->count)return 1;
    AsyncSlot *s=&e->slots[e->head];
    if(!s->ready){
        DWORD r=WaitForSingleObject(s->event,wait);
        if(r==WAIT_TIMEOUT)return 1;
        if(r!=WAIT_OBJECT_0)return -2201;
        s->ready=1;
    }
    NV_ENC_LOCK_BITSTREAM bs={0};bs.version=NV_ENC_LOCK_BITSTREAM_VER;
    bs.outputBitstream=s->bitstream;bs.doNotWait=1;
    NVENCSTATUS r=e->fn.nvEncLockBitstream(e->session,&bs);
    if(r==NV_ENC_ERR_LOCK_BUSY)return 1;
    if(r!=NV_ENC_SUCCESS)return -2200-r;
    s->locked=1;*data=bs.bitstreamBufferPtr;*len=bs.bitstreamSizeInBytes;return 0;
}
int fb_async_release(Engine *e){
    AsyncSlot *s=&e->slots[e->head];
    NV(nvEncUnlockBitstream(e->session,s->bitstream));s->locked=0;
    NV(nvEncUnmapInputResource(e->session,s->mapped));s->mapped=NULL;
    s->ready=s->submitted=0;e->head=(e->head+1)%ASYNC_SLOTS;e->count--;
    return 0;
}
