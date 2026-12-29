// WinHTTP and its TLS stack are used only while checking or fetching a release.
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <winhttp.h>
#include <stdint.h>
#define LOAD(fn,ret,params) ret (WINAPI *fn) params = (void*)GetProcAddress(lib,#fn); if(!fn)goto done
int release_get(int binary,LPCWSTR path,BYTE* dest,DWORD limit,DWORD* used) {
  HMODULE lib=LoadLibraryExW(L"winhttp.dll",NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
  if(!lib)return -1;
  HINTERNET session=NULL,server=NULL,request=NULL;
  DWORD code=0,n=sizeof(code),got=0,policy=WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
  ULONGLONG until=GetTickCount64()+90000;
  int result=-1;
  LOAD(WinHttpCloseHandle,BOOL,(HINTERNET));
  LOAD(WinHttpOpen,HINTERNET,(LPCWSTR,DWORD,LPCWSTR,LPCWSTR,DWORD));
  LOAD(WinHttpSetTimeouts,BOOL,(HINTERNET,int,int,int,int));
  LOAD(WinHttpSetOption,BOOL,(HINTERNET,DWORD,LPVOID,DWORD));
  LOAD(WinHttpConnect,HINTERNET,(HINTERNET,LPCWSTR,INTERNET_PORT,DWORD));
  LOAD(WinHttpOpenRequest,HINTERNET,(HINTERNET,LPCWSTR,LPCWSTR,LPCWSTR,LPCWSTR,LPCWSTR*,DWORD));
  LOAD(WinHttpSendRequest,BOOL,(HINTERNET,LPCWSTR,DWORD,LPVOID,DWORD,DWORD,DWORD_PTR));
  LOAD(WinHttpReceiveResponse,BOOL,(HINTERNET,LPVOID));
  LOAD(WinHttpQueryHeaders,BOOL,(HINTERNET,DWORD,LPCWSTR,LPVOID,LPDWORD,LPDWORD));
  LOAD(WinHttpReadData,BOOL,(HINTERNET,LPVOID,DWORD,LPDWORD));
  session=WinHttpOpen(L"Flashback-Update",WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,NULL,NULL,0);
  if(!session||!WinHttpSetTimeouts(session,5000,8000,8000,15000))goto done;
  server=WinHttpConnect(session,binary?L"github.com":L"api.github.com",443,0);
  if(!server)goto done;
  request=WinHttpOpenRequest(server,L"GET",path,NULL,NULL,NULL,WINHTTP_FLAG_SECURE);
  if(!request||!WinHttpSetOption(request,WINHTTP_OPTION_REDIRECT_POLICY,&policy,sizeof(policy)))goto done;
  if(!WinHttpSendRequest(request,NULL,0,NULL,0,0,0)||!WinHttpReceiveResponse(request,NULL)||
     !WinHttpQueryHeaders(request,WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,NULL,&code,&n,NULL))goto done;
  if(code!=200){result=(int)code;goto done;}
  *used=0;
  while(*used<limit && GetTickCount64()<until){
    if(!WinHttpReadData(request,dest+*used,limit-*used,&got))goto done;
    if(!got){result=200;goto done;}
    *used+=got;
  }
done:
  if(request)WinHttpCloseHandle(request);
  if(server)WinHttpCloseHandle(server);
  if(session)WinHttpCloseHandle(session);
  FreeLibrary(lib);
  return result;
}
