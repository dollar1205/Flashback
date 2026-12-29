// GPU-only D3D11 path for AMF and oneVPL. Entry points are resolved for the
// selected vendor only. One in-flight frame, low delay and no B frames.
#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>
#include <d3d11.h>
#include "amf/core/Factory.h"
#include "amf/components/VideoEncoderVCE.h"
#include "amf/components/VideoEncoderHEVC.h"
#include "amf/components/VideoEncoderAV1.h"
#include "vpl/mfxvideo.h"
#include "vpl/mfxdispatcher.h"

typedef struct {
 HMODULE dll;
 ID3D11Device *dev;
 ID3D11DeviceContext *ctx;
 ID3D11VideoDevice *vd;
 ID3D11VideoContext *vc;
 ID3D11VideoProcessorEnumerator *enumerator;
 ID3D11VideoProcessor *processor;
 ID3D11VideoProcessorInputView *in;
 ID3D11VideoProcessorOutputView *out;
 ID3D11Texture2D *nv12;
 unsigned w,h,fps,codec,preset;
 AMFContext *amf;AMFComponent *encoder;AMFData *packet;
 mfxLoader loader;mfxSession session;mfxBitstream bs;
 void (MFX_CDECL *unload)(mfxLoader);
 mfxStatus (MFX_CDECL *close)(mfxSession);
 mfxStatus (MFX_CDECL *enc_close)(mfxSession);
 mfxStatus (MFX_CDECL *surface)(mfxSession,mfxFrameSurface1**);
 mfxStatus (MFX_CDECL *encode)(mfxSession,mfxEncodeCtrl*,mfxFrameSurface1*,mfxBitstream*,mfxSyncPoint*);
 mfxStatus (MFX_CDECL *sync)(mfxSession,mfxSyncPoint,mfxU32);
} Hardware;
#define REL(x) do{if(x) IUnknown_Release((IUnknown*)(x));}while(0)
#define DX(x) do{HRESULT r_=(x);if(FAILED(r_))return (int)r_;}while(0)
#define AM(x) do{AMF_RESULT r_=(x);if(r_!=AMF_OK)return -1000-(int)r_;}while(0)
#define QS(x) do{mfxStatus r_=(x);if(r_<0 || r_==MFX_WRN_PARTIAL_ACCELERATION)return -2000+(int)r_;}while(0)
#define ABI(h,fn) ((void*)GetProcAddress((h)->dll,fn))
void hw_release(Hardware *e){
 if(e->packet){e->packet->pVtbl->Release(e->packet);e->packet=NULL;}
}
void hw_close(Hardware* e){
 if(!e)return;
 hw_release(e);
 if(e->encoder){e->encoder->pVtbl->Terminate(e->encoder);e->encoder->pVtbl->Release(e->encoder);}
 if(e->amf){e->amf->pVtbl->Terminate(e->amf);e->amf->pVtbl->Release(e->amf);}
 if(e->session){e->enc_close(e->session);e->close(e->session);}
 if(e->loader)e->unload(e->loader);
 free(e->bs.Data);
 REL(e->in);REL(e->out);REL(e->nv12);REL(e->processor);REL(e->enumerator);REL(e->vc);REL(e->vd);REL(e->ctx);
 if(e->dll){FreeLibrary(e->dll);}free(e);
}
static const GUID fb_video_device={0x10ec4d5b,0x975a,0x4689,{0xb9,0xe4,0xd0,0xaa,0xc3,0x0f,0xe3,0x33}};
static const GUID fb_video_context={0x61f21c45,0x3c0e,0x4a74,{0x9c,0xea,0x67,0x10,0x0d,0x9a,0xd5,0xe4}};
static int color_setup(Hardware* e,ID3D11Texture2D *input){
 ID3D11Device_GetImmediateContext(e->dev,&e->ctx);
 DX(ID3D11Device_QueryInterface(e->dev,&fb_video_device,(void**)&e->vd));
 DX(ID3D11DeviceContext_QueryInterface(e->ctx,&fb_video_context,(void**)&e->vc));
 D3D11_VIDEO_PROCESSOR_CONTENT_DESC d={0};
 d.InputFrameFormat=D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;d.InputWidth=d.OutputWidth=e->w;d.InputHeight=d.OutputHeight=e->h;
 d.InputFrameRate.Numerator=d.OutputFrameRate.Numerator=e->fps;d.InputFrameRate.Denominator=d.OutputFrameRate.Denominator=1;
 d.Usage=D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
 DX(ID3D11VideoDevice_CreateVideoProcessorEnumerator(e->vd,&d,&e->enumerator));
 DX(ID3D11VideoDevice_CreateVideoProcessor(e->vd,e->enumerator,0,&e->processor));
 D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC iv={0};iv.ViewDimension=D3D11_VPIV_DIMENSION_TEXTURE2D;
 DX(ID3D11VideoDevice_CreateVideoProcessorInputView(e->vd,(ID3D11Resource*)input,e->enumerator,&iv,&e->in));
 D3D11_TEXTURE2D_DESC td={0};td.Width=e->w;td.Height=e->h;td.MipLevels=td.ArraySize=td.SampleDesc.Count=1;
 td.Format=DXGI_FORMAT_NV12;td.Usage=D3D11_USAGE_DEFAULT;td.BindFlags=D3D11_BIND_RENDER_TARGET;
 DX(ID3D11Device_CreateTexture2D(e->dev,&td,NULL,&e->nv12));
 D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC ov={0};ov.ViewDimension=D3D11_VPOV_DIMENSION_TEXTURE2D;
 DX(ID3D11VideoDevice_CreateVideoProcessorOutputView(e->vd,(ID3D11Resource*)e->nv12,e->enumerator,&ov,&e->out));
 ID3D11VideoContext_VideoProcessorSetStreamAutoProcessingMode(e->vc,e->processor,0,FALSE);
 D3D11_VIDEO_PROCESSOR_COLOR_SPACE color={0};color.YCbCr_Matrix=1;
 ID3D11VideoContext_VideoProcessorSetOutputColorSpace(e->vc,e->processor,&color);
 return 0;
}
#define SET(x,y) do{AMF_RESULT rr;AMF_ASSIGN_PROPERTY_INT64(rr,a,x,y);AM(rr);}while(0)
static int amd(Hardware*e,unsigned bits,unsigned gop){
 e->dll=LoadLibraryExW(L"amfrt64.dll",NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
 if(!e->dll)return -100;
 AMFInit_Fn init=(AMFInit_Fn)ABI(e,"AMFInit");if(!init)return -101;
 AMFFactory *f=NULL;AM(init(AMF_FULL_VERSION,&f));
 AM(f->pVtbl->CreateContext(f,&e->amf));
 AM(e->amf->pVtbl->InitDX11(e->amf,e->dev,AMF_DX11_0));
 unsigned c=e->codec;
 AM(f->pVtbl->CreateComponent(f,e->amf,c==2?AMFVideoEncoder_AV1:c?AMFVideoEncoder_HEVC:AMFVideoEncoderVCE_AVC,&e->encoder));
 AMFComponent*a=e->encoder;
 AMFSize size={(amf_int32)e->w,(amf_int32)e->h}; AMFRate rate={e->fps,1};AMF_RESULT r;
 #define KEY(v) (c==2?AMF_VIDEO_ENCODER_AV1_##v:c?AMF_VIDEO_ENCODER_HEVC_##v:AMF_VIDEO_ENCODER_##v)
 SET(KEY(USAGE),KEY(USAGE_ULTRA_LOW_LATENCY));
 AMF_ASSIGN_PROPERTY_SIZE(r,a,KEY(FRAMESIZE),size);AM(r);
 AMF_ASSIGN_PROPERTY_RATE(r,a,KEY(FRAMERATE),rate);AM(r);
 SET(KEY(RATE_CONTROL_METHOD),KEY(RATE_CONTROL_METHOD_CBR));
 SET(KEY(TARGET_BITRATE),bits);
 SET(KEY(QUALITY_PRESET),e->preset<=2?KEY(QUALITY_PRESET_SPEED):e->preset>=6?KEY(QUALITY_PRESET_QUALITY):KEY(QUALITY_PRESET_BALANCED));
 // Wait inside the driver where available. Older AMF drivers may reject the optional timeout.
 AMF_ASSIGN_PROPERTY_INT64(r,a,KEY(QUERY_TIMEOUT),50);
 if(c==0){SET(AMF_VIDEO_ENCODER_B_PIC_PATTERN,0);SET(AMF_VIDEO_ENCODER_IDR_PERIOD,gop);}
 if(c==1){SET(AMF_VIDEO_ENCODER_HEVC_GOP_SIZE,gop);SET(AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE,AMF_VIDEO_ENCODER_HEVC_HEADER_INSERTION_MODE_IDR_ALIGNED);}
 if(c==2){SET(AMF_VIDEO_ENCODER_AV1_GOP_SIZE,gop);SET(AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE,AMF_VIDEO_ENCODER_AV1_HEADER_INSERTION_MODE_KEY_FRAME_ALIGNED);}
 AM(a->pVtbl->Init(a,AMF_SURFACE_NV12,e->w,e->h));return 0;
}
static int amd_encode(Hardware*e,uint64_t pts,int force,uint8_t **data,uint32_t *len){
 AMFSurface*s=NULL;AM(e->amf->pVtbl->CreateSurfaceFromDX11Native(e->amf,e->nv12,&s,NULL));
 s->pVtbl->SetPts(s,(amf_pts)(pts*10000000/e->fps));AMF_RESULT r=AMF_OK;
 if(force){
  if(e->codec==0){
   AMF_ASSIGN_PROPERTY_BOOL(r,s,AMF_VIDEO_ENCODER_INSERT_SPS,1);
   AMF_ASSIGN_PROPERTY_BOOL(r,s,AMF_VIDEO_ENCODER_INSERT_PPS,1);
   AMF_ASSIGN_PROPERTY_INT64(r,s,AMF_VIDEO_ENCODER_FORCE_PICTURE_TYPE,AMF_VIDEO_ENCODER_PICTURE_TYPE_IDR);
  }else if(e->codec==1){
   AMF_ASSIGN_PROPERTY_BOOL(r,s,AMF_VIDEO_ENCODER_HEVC_INSERT_HEADER,1);
   AMF_ASSIGN_PROPERTY_INT64(r,s,AMF_VIDEO_ENCODER_HEVC_FORCE_PICTURE_TYPE,AMF_VIDEO_ENCODER_HEVC_PICTURE_TYPE_IDR);
  }else{
   AMF_ASSIGN_PROPERTY_BOOL(r,s,AMF_VIDEO_ENCODER_AV1_FORCE_INSERT_SEQUENCE_HEADER,1);
   AMF_ASSIGN_PROPERTY_INT64(r,s,AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE,AMF_VIDEO_ENCODER_AV1_FORCE_FRAME_TYPE_KEY);
  }
 }
 if(r==AMF_OK)r=e->encoder->pVtbl->SubmitInput(e->encoder,(AMFData*)s);
 s->pVtbl->Release(s);AM(r);
 ULONGLONG deadline=GetTickCount64()+2000;
 do{
  r=e->encoder->pVtbl->QueryOutput(e->encoder,&e->packet);
  if(r!=AMF_REPEAT&&r!=AMF_OK) return -1000-r;
  if(e->packet)break;
  Sleep(1);
 }while(GetTickCount64()<deadline);
 if(!e->packet)return -111;
 AMFBuffer*b=(AMFBuffer*)e->packet;
 *data=b->pVtbl->GetNative(b);*len=(uint32_t)b->pVtbl->GetSize(b);return 0;
}
static int intel(Hardware*e,unsigned bits,unsigned gop){
 e->dll=LoadLibraryExW(L"libvpl.dll",NULL,LOAD_LIBRARY_SEARCH_SYSTEM32|LOAD_LIBRARY_SEARCH_APPLICATION_DIR);
 if(!e->dll)e->dll=LoadLibraryExW(L"vpl.dll",NULL,LOAD_LIBRARY_SEARCH_SYSTEM32|LOAD_LIBRARY_SEARCH_APPLICATION_DIR);
 if(!e->dll)return -200;
 mfxLoader(MFX_CDECL*load)(void)=ABI(e,"MFXLoad");
 mfxStatus(MFX_CDECL*enumerate)(mfxLoader,mfxU32,mfxImplCapsDeliveryFormat,mfxHDL*)=ABI(e,"MFXEnumImplementations");
 mfxStatus(MFX_CDECL*release)(mfxLoader,mfxHDL)=ABI(e,"MFXDispReleaseImplDescription");
 mfxStatus(MFX_CDECL*create)(mfxLoader,mfxU32,mfxSession*)=ABI(e,"MFXCreateSession");
 mfxStatus(MFX_CDECL*handle)(mfxSession,mfxHandleType,mfxHDL)=ABI(e,"MFXVideoCORE_SetHandle");
 mfxStatus(MFX_CDECL*init)(mfxSession,mfxVideoParam*)=ABI(e,"MFXVideoENCODE_Init");
 e->unload=ABI(e,"MFXUnload");e->close=ABI(e,"MFXClose");e->enc_close=ABI(e,"MFXVideoENCODE_Close");
 e->surface=ABI(e,"MFXMemory_GetSurfaceForEncode");e->encode=ABI(e,"MFXVideoENCODE_EncodeFrameAsync");e->sync=ABI(e,"MFXVideoCORE_SyncOperation");
 if(!load||!enumerate||!release||!create||!handle||!init||!e->unload||!e->close||!e->enc_close||!e->surface||!e->encode||!e->sync)return -201;
 e->loader=load();if(!e->loader)return -202;
 for(unsigned i=0;i<64;i++){
  mfxImplDescription*d=NULL;if(enumerate(e->loader,i,MFX_IMPLCAPS_IMPLDESCSTRUCTURE,(mfxHDL*)&d)<0||!d)break;
  int ok=d->Impl==MFX_IMPL_TYPE_HARDWARE&&d->VendorID==0x8086&&d->AccelerationMode==MFX_ACCEL_MODE_VIA_D3D11 && d->ApiVersion.Major>=2;
  release(e->loader,d);
  if(ok&&create(e->loader,i,&e->session)==MFX_ERR_NONE)break;
 }
 if(!e->session)return -203;
 QS(handle(e->session,MFX_HANDLE_D3D11_DEVICE,e->dev));
 mfxVideoParam p={0};p.AsyncDepth=1;p.IOPattern=MFX_IOPATTERN_IN_VIDEO_MEMORY;
 p.mfx.CodecId=e->codec==2?MFX_CODEC_AV1:e->codec?MFX_CODEC_HEVC:MFX_CODEC_AVC;
 p.mfx.TargetUsage=8-e->preset;p.mfx.GopPicSize=gop;p.mfx.GopRefDist=1;p.mfx.IdrInterval=0;
 p.mfx.RateControlMethod=MFX_RATECONTROL_CBR;p.mfx.BRCParamMultiplier=bits>65000000?2:1;
 p.mfx.TargetKbps=bits/(1000*p.mfx.BRCParamMultiplier);p.mfx.MaxKbps=p.mfx.TargetKbps;
 mfxFrameInfo*f=&p.mfx.FrameInfo;f->FourCC=MFX_FOURCC_NV12;f->ChromaFormat=MFX_CHROMAFORMAT_YUV420;
 f->PicStruct=MFX_PICSTRUCT_PROGRESSIVE;f->FrameRateExtN=e->fps;f->FrameRateExtD=1;
 f->CropW=e->w;f->CropH=e->h;f->Width=(e->w+15)&~15;f->Height=(e->h+15)&~15;
 QS(init(e->session,&p));
 e->bs.MaxLength=e->w*e->h*2+1048576;
 e->bs.Data=malloc(e->bs.MaxLength);if(!e->bs.Data)return -1;return 0;
}
static int intel_encode(Hardware*e,uint64_t pts,int force,uint8_t **data,uint32_t *len){
 mfxFrameSurface1*s=NULL;QS(e->surface(e->session,&s));
 if(!s||!s->FrameInterface)return -210;
 mfxHDL h=NULL;mfxResourceType type=0;
 if(s->FrameInterface->GetNativeHandle(s,&h,&type)<0||!h||type!=MFX_RESOURCE_DX11_TEXTURE){s->FrameInterface->Release(s);return -211;}
 // oneVPL owns aligned surfaces, so copy the active region on the GPU.
 ID3D11DeviceContext_CopySubresourceRegion(e->ctx,(ID3D11Resource*)h,0,0,0,0,(ID3D11Resource*)e->nv12,0,NULL);
 s->Data.TimeStamp=pts*90000/e->fps;
 mfxEncodeCtrl c={0}; if(force)c.FrameType=MFX_FRAMETYPE_I|MFX_FRAMETYPE_REF|MFX_FRAMETYPE_IDR;
 mfxSyncPoint sp=NULL;e->bs.DataLength=e->bs.DataOffset=0;mfxStatus r;
 ULONGLONG deadline=GetTickCount64()+2000;
 do{r=e->encode(e->session,&c,s,&e->bs,&sp);if(r!=MFX_WRN_DEVICE_BUSY)break;Sleep(1);}while(GetTickCount64()<deadline);
 s->FrameInterface->Release(s);QS(r);if(!sp)return -212;
 r=e->sync(e->session,sp,2000);if(r!=MFX_ERR_NONE)return -213;
 *data=e->bs.Data+e->bs.DataOffset;*len=e->bs.DataLength;return 0;
}
int hw_open(Hardware**out,ID3D11Device*d,ID3D11Texture2D*input,unsigned vendor,unsigned codec,unsigned w,unsigned h,unsigned fps,unsigned bits,unsigned gop,unsigned preset){
 Hardware*e=calloc(1,sizeof(*e));*out=e;if(!e)return -1;
 e->dev=d;e->preset=preset;e->codec=codec;e->w=w;e->h=h;e->fps=fps;
 int result=color_setup(e,input);if(result)return result;
 return vendor==0x1002?amd(e,bits,gop):vendor==0x8086?intel(e,bits,gop):-99;
}
int hw_encode(Hardware*e,uint64_t pts,int force,uint8_t**data,uint32_t*len){
 D3D11_VIDEO_PROCESSOR_STREAM stream={0};stream.Enable=TRUE;stream.pInputSurface=e->in;
 DX(ID3D11VideoContext_VideoProcessorBlt(e->vc,e->processor,e->out,0,1,&stream));
 return e->encoder?amd_encode(e,pts,force,data,len):intel_encode(e,pts,force,data,len);
}
