#define COBJMACROS
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <mfplay.h>
#include <stdint.h>
typedef struct { HMODULE module; IMFPMediaPlayer *p; } Preview;
typedef HRESULT (WINAPI *MakePlayer)(LPCWSTR,BOOL,MFP_CREATION_OPTIONS,IMFPMediaPlayerCallback*,HWND,IMFPMediaPlayer**);
void preview_close(Preview *v){
 if(!v)return;
 if(v->p){IMFPMediaPlayer_Shutdown(v->p);IMFPMediaPlayer_Release(v->p);}
 if(v->module)FreeLibrary(v->module);
 free(v);
}
Preview* preview_open(HWND h,LPCWSTR file){
 Preview*v=calloc(1,sizeof(*v));if(!v)return NULL;
 v->module=LoadLibraryExW(L"mfplay.dll",NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
 MakePlayer create=v->module?(MakePlayer)(void*)GetProcAddress(v->module,"MFPCreateMediaPlayer"):NULL;
 if(!create||FAILED(create(file,TRUE,0,NULL,h,&v->p))){preview_close(v);return NULL;}
 return v;
}
int64_t preview_control(Preview*v,int op,int64_t at){
 if(!v)return -1;
 const GUID zero={0}; PROPVARIANT stamp={0};HRESULT hr;
 switch(op){
 case 1:hr=IMFPMediaPlayer_Play(v->p);break;
 case 2:hr=IMFPMediaPlayer_Pause(v->p);break;
 case 3:stamp.vt=VT_I8;stamp.hVal.QuadPart=at;hr=IMFPMediaPlayer_SetPosition(v->p,&zero,&stamp);break;
 case 4:hr=IMFPMediaPlayer_UpdateVideo(v->p);break;
 default:hr=IMFPMediaPlayer_GetPosition(v->p,&zero,&stamp);
 if(SUCCEEDED(hr))return stamp.hVal.QuadPart;
 }
 return FAILED(hr)?-1:0;
}
