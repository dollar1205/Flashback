// Fixed 160x96 sample grid, fully GPU-side RGB comparison. Only 240 counts
// (960 bytes) cross to CPU; nonblocking readback on the next capture tick.
typedef struct {
    ID3D11ComputeShader *shader;
    ID3D11ShaderResourceView *image;
    ID3D11Buffer *previous,*counts,*readback;
    ID3D11UnorderedAccessView *history,*output;
    int pending,initialized;
} Motion;

static void motion_close(Motion *m) {
    DROP(m->shader);DROP(m->image);DROP(m->history);DROP(m->output);
    DROP(m->previous);DROP(m->counts);DROP(m->readback);
    m->pending=m->initialized=0;
}
static int motion_init(Motion *m,ID3D11Device *d,ID3D11Texture2D *target) {
    static const char source[]=
        "Texture2D<float4> image:register(t0);"
        "RWStructuredBuffer<uint> previous:register(u0);"
        "RWStructuredBuffer<uint> counts:register(u1);"
        "groupshared uint changed;"
        "[numthreads(8,8,1)] void main(uint3 p:SV_DispatchThreadID,uint3 g:SV_GroupID,uint i:SV_GroupIndex){"
        " if(i==0)changed=0; GroupMemoryBarrierWithGroupSync();"
        " uint w,h;image.GetDimensions(w,h);"
        " uint2 q=min(uint2(w-1,h-1),((p.xy*2+1)*uint2(w,h))/uint2(320,192));"
        " uint3 c=(uint3)round(saturate(image.Load(int3(q,0)).rgb)*255);"
        " uint k=p.y*160+p.x; uint old=previous[k];"
        " int3 delta=abs(int3(c)-int3(old&255,(old>>8)&255,(old>>16)&255));"
        " previous[k]=c.x|(c.y<<8)|(c.z<<16);"
        " if(max(delta.x,max(delta.y,delta.z))>=12)InterlockedAdd(changed,1);"
        " GroupMemoryBarrierWithGroupSync();if(i==0)counts[g.y*20+g.x]=changed; }";
    ID3DBlob *code=NULL;
    HRESULT rc=D3DCompile(source,sizeof(source)-1,NULL,NULL,NULL,"main","cs_5_0",D3DCOMPILE_OPTIMIZATION_LEVEL3,0,&code,NULL);
    if(FAILED(rc))return (int)rc;
    rc=ID3D11Device_CreateComputeShader(d,ID3D10Blob_GetBufferPointer(code),ID3D10Blob_GetBufferSize(code),NULL,&m->shader);
    DROP(code);if(FAILED(rc))return (int)rc;
    HR(ID3D11Device_CreateShaderResourceView(d,(ID3D11Resource*)target,NULL,&m->image));
    D3D11_BUFFER_DESC b={0};b.ByteWidth=160*96*4;b.Usage=D3D11_USAGE_DEFAULT;
    b.BindFlags=D3D11_BIND_UNORDERED_ACCESS;b.MiscFlags=D3D11_RESOURCE_MISC_BUFFER_STRUCTURED;b.StructureByteStride=4;
    HR(ID3D11Device_CreateBuffer(d,&b,NULL,&m->previous));
    D3D11_UNORDERED_ACCESS_VIEW_DESC u={0};u.Format=DXGI_FORMAT_UNKNOWN;u.ViewDimension=D3D11_UAV_DIMENSION_BUFFER;
    u.Buffer.NumElements=160*96;
    HR(ID3D11Device_CreateUnorderedAccessView(d,(ID3D11Resource*)m->previous,&u,&m->history));
    b.ByteWidth=240*4;u.Buffer.NumElements=240;
    HR(ID3D11Device_CreateBuffer(d,&b,NULL,&m->counts));
    HR(ID3D11Device_CreateUnorderedAccessView(d,(ID3D11Resource*)m->counts,&u,&m->output));
    b.Usage=D3D11_USAGE_STAGING;b.BindFlags=0;b.CPUAccessFlags=D3D11_CPU_ACCESS_READ;b.MiscFlags=0;b.StructureByteStride=0;
    HR(ID3D11Device_CreateBuffer(d,&b,NULL,&m->readback));
    return 0;
}
// -1: unavailable/initializing; -2: no result; -4: readback busy.
// GPU commands are ordered in the existing immediate context.
static int motion_tick(Motion *m,ID3D11DeviceContext *c,int fresh,int blocking) {
    int score=-2;
    if(m->pending){
        D3D11_MAPPED_SUBRESOURCE map;
        HRESULT rc=ID3D11DeviceContext_Map(c,(ID3D11Resource*)m->readback,0,D3D11_MAP_READ,blocking?0:D3D11_MAP_FLAG_DO_NOT_WAIT,&map);
        if(rc==DXGI_ERROR_WAS_STILL_DRAWING)return -4;
        if(FAILED(rc))return -3;
        score=0;const uint32_t *p=map.pData;
        for(unsigned i=0;i<240;i++)score+=(int)p[i];
        ID3D11DeviceContext_Unmap(c,(ID3D11Resource*)m->readback,0);
        m->pending=0;
        if(!m->initialized){m->initialized=1;score=-1;}
    }
    if(fresh){
        ID3D11UnorderedAccessView *views[2]={m->history,m->output};
        ID3D11DeviceContext_CSSetShader(c,m->shader,NULL,0);
        ID3D11DeviceContext_CSSetShaderResources(c,0,1,&m->image);
        ID3D11DeviceContext_CSSetUnorderedAccessViews(c,0,2,views,NULL);
        ID3D11DeviceContext_Dispatch(c,20,12,1);
        ID3D11ShaderResourceView *empty=NULL;views[0]=views[1]=NULL;
        ID3D11DeviceContext_CSSetShaderResources(c,0,1,&empty);
        ID3D11DeviceContext_CSSetUnorderedAccessViews(c,0,2,views,NULL);
        ID3D11DeviceContext_CSSetShader(c,NULL,NULL,0);
        ID3D11DeviceContext_CopyResource(c,(ID3D11Resource*)m->readback,(ID3D11Resource*)m->counts);
        m->pending=1;
        // Normal capture submits at least 30 pictures/sec. Let the driver
        // batch GPU commands; only the blocking WARP test explicitly flushes.
        if(blocking)ID3D11DeviceContext_Flush(c);
        if(!m->initialized)score=-1;
    }
    return score;
}
