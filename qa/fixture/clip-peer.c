/* Portico test fixture (MIT), never shipped. Loopback-only, NLA with transient qa.sam.
 * Paint a tiny viewport and expose the cliprdr channel from the FreeRDP server side.
 * The peer advertises CF_UNICODETEXT itself, answers the client's data request and
 * asks for the client's text, so both directions are driven by a foreign implementation,
 * not by a second copy of Portico's own channel. */
#include <freerdp/freerdp.h>
#include <freerdp/listener.h>
#include <freerdp/crypto/crypto.h>
#include <freerdp/settings.h>
#include <freerdp/input.h>
#include <freerdp/update.h>
#include <freerdp/channels/wtsvc.h>
#include <freerdp/channels/channels.h>
#include <freerdp/channels/cliprdr.h>
#include <freerdp/server/cliprdr.h>
#include <winpr/synch.h>
#include <winpr/wlog.h>
#include <winpr/ssl.h>
#include <winpr/winsock.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* Synthetic only: never the workstation clipboard. */
static const WCHAR REMOTE_TEXT[] = L"remote text from peer";
#define REMOTE_CHARS (sizeof(REMOTE_TEXT)/sizeof(WCHAR) - 1)

typedef struct {
    rdpContext base;
    int row, col, vr, hr, px, py;
    CliprdrServerContext *clip;
    HANDLE vcm;
    int started, caps, offered, client_listed, asked, answered, got, failed;
    UINT (*origCaps)(CliprdrServerContext*, const CLIPRDR_CAPABILITIES*);
    UINT (*origReady)(CliprdrServerContext*, const CLIPRDR_MONITOR_READY*);
} Grid;

static int between(int x,int a,int b){return x<a?a:x>b?b:x;}

static void hexline(const char *tag,const BYTE *data,UINT32 len){
    fprintf(stderr,"%s %u ",tag,(unsigned)len);
    for(UINT32 i=0;i<len && i<160;i++)fprintf(stderr,"%02x",data[i]);
    fprintf(stderr,"\n");
}

static BOOL draw(rdpContext *ctx) {
    enum { W=48, H=36 }; BYTE pixels[W*H*4]; Grid *g=(Grid*)ctx;
    for(int y=0;y<H;y++) for(int x=0;x<W;x++) {
        BYTE *p=pixels+4*((H-1-y)*W+x); /* bottom-up BGRX */
        p[0]=51; p[1]=(BYTE)(77+g->col+x/6); p[2]=(BYTE)(140+g->row+y/6); p[3]=0xff;
    }
    BITMAP_DATA tile={0}; tile.destRight=W-1;tile.destBottom=H-1;tile.width=W;tile.height=H;
    tile.bitsPerPixel=32;tile.bitmapLength=sizeof(pixels);tile.bitmapDataStream=pixels;
    BITMAP_UPDATE update={.number=1,.rectangles=&tile,.skipCompression=TRUE};
    return ctx->update->BitmapUpdate(ctx,&update);
}

/* Client capabilities arrive only after our Monitor Ready, so the client channel
 * is open by then and our own Format List is safe to send. */
static UINT on_caps(CliprdrServerContext *c,const CLIPRDR_CAPABILITIES *caps){
    Grid *g=(Grid*)c->rdpcontext;(void)caps;g->caps=1;fprintf(stderr,"QA_CLIP CAPS\n");return CHANNEL_RC_OK;
}
static UINT on_list(CliprdrServerContext *c,const CLIPRDR_FORMAT_LIST *list){
    Grid *g=(Grid*)c->rdpcontext;
    fprintf(stderr,"QA_CLIP LIST %u",(unsigned)list->numFormats);
    for(UINT32 i=0;i<list->numFormats;i++)fprintf(stderr," %u",(unsigned)list->formats[i].formatId);
    fprintf(stderr,"\n");
    g->client_listed=1;
    return CHANNEL_RC_OK;
}
/* The client asked for our text: answer with the synthetic string. */
static UINT on_request(CliprdrServerContext *c,const CLIPRDR_FORMAT_DATA_REQUEST *req){
    Grid *g=(Grid*)c->rdpcontext;
    fprintf(stderr,"QA_CLIP REQ %u\n",(unsigned)req->requestedFormatId);
    CLIPRDR_FORMAT_DATA_RESPONSE resp={0};
    resp.common.msgType=CB_FORMAT_DATA_RESPONSE;
    if(req->requestedFormatId==CF_UNICODETEXT){
        resp.common.msgFlags=CB_RESPONSE_OK;
        resp.common.dataLen=(UINT32)(REMOTE_CHARS*sizeof(WCHAR))+2; /* trailing NUL like Windows */
        resp.requestedFormatData=(const BYTE*)REMOTE_TEXT;
        if(c->ServerFormatDataResponse(c,&resp)!=CHANNEL_RC_OK){g->failed=1;return CHANNEL_RC_OK;}
        fprintf(stderr,"QA_CLIP SENT %u\n",(unsigned)resp.common.dataLen);
    }else{
        resp.common.msgFlags=CB_RESPONSE_FAIL;
        resp.common.dataLen=0;
        if(c->ServerFormatDataResponse(c,&resp)!=CHANNEL_RC_OK){g->failed=1;return CHANNEL_RC_OK;}
        fprintf(stderr,"QA_CLIP SENT 0\n");
    }
    return CHANNEL_RC_OK;
}
/* The client answered our data request: keep the exact bytes for the report. */
static UINT on_data(CliprdrServerContext *c,const CLIPRDR_FORMAT_DATA_RESPONSE *resp){
    Grid *g=(Grid*)c->rdpcontext;
    if((resp->common.msgFlags & CB_RESPONSE_FAIL)||!resp->requestedFormatData||!resp->common.dataLen){
        g->failed=1;fprintf(stderr,"QA_CLIP GOT 0\n");return CHANNEL_RC_OK;
    }
    hexline("QA_CLIP GOT",resp->requestedFormatData,resp->common.dataLen);
    g->got=1;
    return CHANNEL_RC_OK;
}

/* Instrumentation: prove the server actually attempted its own PDUs, and with
 * which return code. Without this the only evidence was silence. */
static UINT trace_caps(CliprdrServerContext *c,const CLIPRDR_CAPABILITIES *caps){
    Grid *g=(Grid*)c->rdpcontext;UINT rc=g->origCaps(c,caps);
    fprintf(stderr,"QA_CLIP SENDCAPS %u\n",(unsigned)rc);return rc;
}
static UINT trace_ready(CliprdrServerContext *c,const CLIPRDR_MONITOR_READY *r){
    Grid *g=(Grid*)c->rdpcontext;UINT rc=g->origReady(c,r);
    fprintf(stderr,"QA_CLIP SENDREADY %u\n",(unsigned)rc);return rc;
}

/* Bring the channel up once the peer has a joined virtual channel manager. */
static void clip_up(Grid *g){
    if(g->started||!g->clip)return;
    UINT rc=g->clip->Start(g->clip);
    fprintf(stderr,"QA_CLIP STARTRC %u\n",(unsigned)rc);
    if(rc!=CHANNEL_RC_OK)return;
    g->started=1;fprintf(stderr,"QA_CLIP START\n");
}
/* One pending step per wake: sends happen outside the channel's own callbacks. */
static void clip_drive(Grid *g){
    if(!g->started)return;
    /* Our own offer must not depend on the client's list: the client sends its
     * list right after capabilities, and tying both to one flag made the
     * server-side direction never advertised at all. */
    if(g->caps&&!g->offered){
        CLIPRDR_FORMAT format={0};CLIPRDR_FORMAT_LIST list={0};
        format.formatId=CF_UNICODETEXT;format.formatName=NULL;
        list.common.msgType=CB_FORMAT_LIST;list.numFormats=1;list.formats=&format;
        if(g->clip->ServerFormatList(g->clip,&list)==CHANNEL_RC_OK){g->offered=1;fprintf(stderr,"QA_CLIP OFFERED\n");}
        return;
    }
    if(g->offered&&g->got==0&&g->asked==0){
        CLIPRDR_FORMAT_DATA_REQUEST req={0};
        req.common.msgType=CB_FORMAT_DATA_REQUEST;req.requestedFormatId=CF_UNICODETEXT;
        /* FreeRDP allocates the PDU stream as dataLen+8 and then writes the
         * four-byte format id without a capacity check: leaving dataLen at 0
         * trips winpr's assert and kills the peer mid-handshake. */
        req.common.dataLen=sizeof(UINT32);
        if(g->clip->ServerFormatDataRequest(g->clip,&req)==CHANNEL_RC_OK){g->asked=1;fprintf(stderr,"QA_CLIP ASKED\n");}
    }
}

static BOOL activate(freerdp_peer *p) {
    Grid *g=(Grid*)p->context;g->row=13;g->col=8;g->px=-1;g->py=-1;
    rdpSettings *s=p->context->settings;
    fprintf(stderr,"QA_OPTS %u %u %u %u\n",freerdp_settings_get_uint32(s,FreeRDP_DesktopWidth),freerdp_settings_get_uint32(s,FreeRDP_DesktopHeight),freerdp_settings_get_uint32(s,FreeRDP_ColorDepth),freerdp_settings_get_uint32(s,FreeRDP_PerformanceFlags));
    fprintf(stderr,"QA_READY\n"); return draw(p->context);
}
static BOOL mouse(rdpInput *in,UINT16 flags,UINT16 x,UINT16 y) {
    Grid *g=(Grid*)in->context;
    fprintf(stderr,"QA_MOUSE %u %u %u\n",(unsigned)flags,(unsigned)x,(unsigned)y);
    if(flags & PTR_FLAGS_MOVE){g->px=x;g->py=y;}
    if(!(flags&(PTR_FLAGS_WHEEL|PTR_FLAGS_HWHEEL)))return TRUE;
    int u=(int)(flags & 0x1ff); if(u & 0x100) u-=512;
    if(g->px>=0 && g->py>=0 && g->px<1024 && g->py<768){
        if(flags & PTR_FLAGS_WHEEL){g->vr-=u;g->row=between(g->row+g->vr/120,0,80);g->vr%=120;}
        else{g->hr+=u;g->col=between(g->col+g->hr/120,0,80);g->hr%=120;}
    }
    fprintf(stderr,"QA_SCROLL %u %d %d %d %d %d\n",(unsigned)flags,u,g->px,g->py,g->row,g->col);
    return draw(in->context);
}
static BOOL key(rdpInput *in,UINT16 flags,UINT8 code){(void)in;fprintf(stderr,"QA_SCANCODE %u %u\n",(unsigned)code,(unsigned)flags);return TRUE;}
static BOOL unicode(rdpInput *in,UINT16 flags,UINT16 code){(void)in;fprintf(stderr,"QA_UNICODE %u %u\n",(unsigned)code,(unsigned)flags);return TRUE;}
static BOOL reached(freerdp_peer *p,CONNECTION_STATE state){(void)p;fprintf(stderr,"QA_STATE %d\n",(int)state);return TRUE;}
static BOOL post_connect(freerdp_peer *p){
    Grid *g=(Grid*)p->context;HANDLE vcm;
    fprintf(stderr,"QA_STAGE 4\n");
    vcm=WTSOpenServerA((LPSTR)p->context);
    if(!vcm||vcm==INVALID_HANDLE_VALUE){fprintf(stderr,"QA_CLIP NOVCM\n");return TRUE;}
    g->clip=cliprdr_server_context_new(vcm);
    if(!g->clip){fprintf(stderr,"QA_CLIP NOCONTEXT\n");return TRUE;}
    g->clip->rdpcontext=p->context;
    g->clip->useLongFormatNames=TRUE;
    g->origCaps=g->clip->ServerCapabilities;g->origReady=g->clip->MonitorReady;
    g->clip->ServerCapabilities=trace_caps;g->clip->MonitorReady=trace_ready;
    g->clip->ClientCapabilities=on_caps;
    g->clip->ClientFormatList=on_list;
    g->clip->ClientFormatDataRequest=on_request;
    g->clip->ClientFormatDataResponse=on_data;
    g->vcm=vcm;fprintf(stderr,"QA_CLIP CREATED\n");
    return TRUE;
}
static BOOL login(freerdp_peer*p,const SEC_WINNT_AUTH_IDENTITY *id,BOOL authenticated){(void)p;(void)id;fprintf(stderr,"QA_LOGIN %d\n",(int)authenticated);return authenticated;}
static BOOL serve(freerdp_listener *ls,freerdp_peer *p){
    (void)ls;fprintf(stderr,"QA_STAGE 1\n");p->ContextSize=sizeof(Grid);if(!freerdp_peer_context_new(p)){freerdp_peer_free(p);return TRUE;}
    fprintf(stderr,"QA_STAGE 2\n");
    rdpSettings*s=p->context->settings;
    rdpPrivateKey*k=freerdp_key_new_from_file_enc("server.key",NULL);rdpCertificate*c=freerdp_certificate_new_from_file("server.crt");
    if(!k||!c||!freerdp_settings_set_pointer_len(s,FreeRDP_RdpServerRsaKey,k,1)||!freerdp_settings_set_pointer_len(s,FreeRDP_RdpServerCertificate,c,1))goto done;
    if(!freerdp_settings_set_bool(s,FreeRDP_RdpSecurity,FALSE)||!freerdp_settings_set_bool(s,FreeRDP_TlsSecurity,FALSE)||!freerdp_settings_set_bool(s,FreeRDP_NlaSecurity,TRUE)||!freerdp_settings_set_string(s,FreeRDP_AuthenticationPackageList,"ntlm")||!freerdp_settings_set_string(s,FreeRDP_NtlmSamFile,"qa.sam")||!freerdp_settings_set_bool(s,FreeRDP_HasHorizontalWheel,TRUE)||!freerdp_settings_set_uint32(s,FreeRDP_ColorDepth,32))goto done;
    if(!freerdp_settings_set_bool(s,FreeRDP_ExtSecurity,FALSE)||!freerdp_settings_set_uint32(s,FreeRDP_EncryptionLevel,2))goto done;
    p->ReachedState=reached;p->PostConnect=post_connect;p->Activate=activate;p->Logon=login;p->context->input->MouseEvent=mouse;p->context->input->KeyboardEvent=key;p->context->input->UnicodeKeyboardEvent=unicode;
    if(!p->Initialize(p))goto done;
    for(;;){
    Grid *g=(Grid*)p->context;
    clip_up(g);clip_drive(g);
    /* FreeRDP keeps every static channel write in the channel manager's queue;
    * only a CheckFileDescriptor on that manager puts it on the wire (the same
    * step the FreeRDP server sample performs). Without it the server's
    * Capabilities and Monitor Ready stay queued and the client sees nothing. */
    if(g->vcm&&WTSVirtualChannelManagerCheckFileDescriptor(g->vcm)!=TRUE){fprintf(stderr,"QA_CLIP VCMFAIL\n");break;}
    HANDLE h[32];DWORD n=p->GetEventHandles(p,h,32);if(!n||WaitForMultipleObjects(n,h,FALSE,50)==WAIT_FAILED||!p->CheckFileDescriptor(p)){fprintf(stderr,"QA_CLIP PEERFD n=%u\n",(unsigned)n);break;}
    }
    p->Disconnect(p);
done:freerdp_peer_context_free(p);freerdp_peer_free(p);return TRUE;
}
int main(int argc,char**argv){
    if(argc!=2)return 2;char *end=NULL;long port=strtol(argv[1],&end,10);if(!*argv[1]||*end||port<=1024||port>65535)return 2;
    WSADATA ws;if(WSAStartup(MAKEWORD(2,2),&ws)||!winpr_InitializeSSL(WINPR_SSL_INIT_DEFAULT))return 3;
    /* Server-side channels must go through FreeRDP's own WTS table; the default one is Win32's. */
    if(!WTSRegisterWtsApiFunctionTable(FreeRDP_InitWtsApi()))return 3;setvbuf(stderr,NULL,_IONBF,0);
    /* Diagnostics only: the stand filters its own QA_ lines out of this stream. */
    WLog_SetLogLevel(WLog_GetRoot(),WLOG_DEBUG);
    freerdp_listener*l=freerdp_listener_new();if(!l)return 3;l->PeerAccepted=serve;
    if(!l->Open(l,"127.0.0.1",(UINT16)port))return 4;fprintf(stderr,"QA_LISTEN 127.0.0.1\n");
    for(;;){HANDLE h[8];DWORD n=l->GetEventHandles(l,h,8);if(!n||WaitForMultipleObjects(n,h,FALSE,500)==WAIT_FAILED||!l->CheckFileDescriptor(l))break;}
    l->Close(l);freerdp_listener_free(l);WSACleanup();return 0;
}