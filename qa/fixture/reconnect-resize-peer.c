/* Portico test fixture (MIT), never shipped. Loopback-only, NLA with transient qa.sam.
 * Reconnect + resize stand: the FIRST connection behaves like wheel-peer (it paints
 * the usual tile and reports input) so the client's own reconnect can be exercised
 * by cutting the relay. The SECOND connection, after ~1.5 s from its activation,
 * changes FreeRDP_DesktopWidth/Height and calls update->DesktopResize, which is
 * FreeRDP's public entry into rdp_server_reactivate: the server sends Deactivate All
 * and then Demand Active carrying the NEW sizes, and the whole new desktop is later
 * repainted in one uniform colour. QA_CONN <n> marks which connection produced a
 * line, so the runner never has to guess which session resized. */
#include <freerdp/freerdp.h>
#include <freerdp/listener.h>
#include <freerdp/crypto/crypto.h>
#include <freerdp/settings.h>
#include <freerdp/input.h>
#include <freerdp/update.h>
#include <winpr/synch.h>
#include <winpr/sysinfo.h>
#include <winpr/ssl.h>
#include <winpr/winsock.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum { NEW_W = 640, NEW_H = 480, TILE_W = 160, TILE_H = 80 };
/* Connections are served one after another by this single-threaded listener. */
static int g_conn = 0;

typedef struct { rdpContext base; int row, col, vr, hr, px, py; unsigned long long t0, t1; int phase; int conn; } Grid;
static int between(int x,int a,int b){return x<a?a:x>b?b:x;}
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
/* Whole new desktop in one uniform colour, in tiles that stay below the
 * fast-path PDU length cap. Uniform colour is orientation-proof. */
#define PAINT_RESIZE  0   /* rgba 200,100,50 - the new-size repaint */
#define PAINT_KEY     1   /* rgba 10,200,60  - a keyboard event after it */
static BOOL draw_new(rdpContext *ctx, int paint) {
    static BYTE pixels[TILE_W*TILE_H*4];
    BYTE r=200,g=100,b=50;
    if(paint==PAINT_KEY){r=10;g=200;b=60;}
    for(int i=0;i<TILE_W*TILE_H;i++){BYTE *p=pixels+4*i;p[0]=b;p[1]=g;p[2]=r;p[3]=0xff;}
    for(int ty=0;ty<NEW_H;ty+=TILE_H) for(int tx=0;tx<NEW_W;tx+=TILE_W) {
        BITMAP_DATA tile={0}; tile.destLeft=tx;tile.destTop=ty;
        tile.destRight=tx+TILE_W-1;tile.destBottom=ty+TILE_H-1;
        tile.width=TILE_W;tile.height=TILE_H;
        tile.bitsPerPixel=32;tile.bitmapLength=sizeof(pixels);tile.bitmapDataStream=pixels;
        BITMAP_UPDATE update={.number=1,.rectangles=&tile,.skipCompression=TRUE};
        if(!ctx->update->BitmapUpdate(ctx,&update))return FALSE;
    }
    return TRUE;
}
static BOOL activate(freerdp_peer *p) {
    /* phase is NOT reset here: FreeRDP calls Activate again after every
     * reactivation, and resetting it would fire a fresh resize each time. */
    Grid *g=(Grid*)p->context;g->row=13;g->col=8;g->px=-1;g->py=-1;g->t0=GetTickCount();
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
static BOOL key(rdpInput *in,UINT16 flags,UINT8 code) {
    Grid *g=(Grid*)in->context;
    fprintf(stderr,"QA_SCANCODE %u %u %d\n",(unsigned)code,(unsigned)flags,g->conn);
    /* After the size change the answer is a repaint in a colour that exists for
     * no other reason: the frame itself proves the event crossed the new size. */
    if(g->phase>=2 && draw_new(in->context,PAINT_KEY))fprintf(stderr,"QA_INPUT_DRAWN %d %d\n",NEW_W,NEW_H);
    return TRUE;
}
static BOOL unicode(rdpInput *in,UINT16 flags,UINT16 code){(void)in;(void)flags;fprintf(stderr,"QA_UNICODE %u\n",(unsigned)code);return TRUE;}
static BOOL reached(freerdp_peer *p,CONNECTION_STATE state){(void)p;fprintf(stderr,"QA_STATE %d\n",(int)state);return TRUE;}
static BOOL post_connect(freerdp_peer *p){(void)p;fprintf(stderr,"QA_STAGE 4\n");return TRUE;}
static BOOL login(freerdp_peer*p,const SEC_WINNT_AUTH_IDENTITY *id,BOOL authenticated){(void)p;(void)id;fprintf(stderr,"QA_LOGIN %d\n",(int)authenticated);return authenticated;}
static BOOL serve(freerdp_listener *ls,freerdp_peer *p){
    (void)ls;fprintf(stderr,"QA_STAGE 1\n");p->ContextSize=sizeof(Grid);if(!freerdp_peer_context_new(p)){freerdp_peer_free(p);return TRUE;}
    Grid *self=(Grid*)p->context;self->phase=0;self->t0=0;self->conn=++g_conn;
    fprintf(stderr,"QA_CONN %d\n",self->conn);
    fprintf(stderr,"QA_STAGE 2\n");
    rdpSettings*s=p->context->settings;
    rdpPrivateKey*k=freerdp_key_new_from_file_enc("server.key",NULL);rdpCertificate*c=freerdp_certificate_new_from_file("server.crt");
    if(!k||!c||!freerdp_settings_set_pointer_len(s,FreeRDP_RdpServerRsaKey,k,1)||!freerdp_settings_set_pointer_len(s,FreeRDP_RdpServerCertificate,c,1))goto done;
    if(!freerdp_settings_set_bool(s,FreeRDP_RdpSecurity,FALSE)||!freerdp_settings_set_bool(s,FreeRDP_TlsSecurity,FALSE)||!freerdp_settings_set_bool(s,FreeRDP_NlaSecurity,TRUE)||!freerdp_settings_set_string(s,FreeRDP_AuthenticationPackageList,"ntlm")||!freerdp_settings_set_string(s,FreeRDP_NtlmSamFile,"qa.sam")||!freerdp_settings_set_bool(s,FreeRDP_HasHorizontalWheel,TRUE)||!freerdp_settings_set_uint32(s,FreeRDP_ColorDepth,32))goto done;
    if(!freerdp_settings_set_bool(s,FreeRDP_ExtSecurity,FALSE)||!freerdp_settings_set_uint32(s,FreeRDP_EncryptionLevel,2))goto done;
    p->ReachedState=reached;p->PostConnect=post_connect;p->Activate=activate;p->Logon=login;p->context->input->MouseEvent=mouse;p->context->input->KeyboardEvent=key;p->context->input->UnicodeKeyboardEvent=unicode;
    if(!p->Initialize(p))goto done;
    for(;;){HANDLE h[32];DWORD n=p->GetEventHandles(p,h,32);if(!n||WaitForMultipleObjects(n,h,FALSE,500)==WAIT_FAILED||!p->CheckFileDescriptor(p))break;
        Grid *g=(Grid*)p->context;
        /* Only the reconnected session resizes: the first connection is the one the
         * runner cuts, so a resize there would be evidence of nothing. */
        if(g->conn>=2 && g->phase==0 && g->t0!=0 && GetTickCount()-g->t0>1500){
            g->phase=1;g->t1=GetTickCount();
            freerdp_settings_set_uint32(s,FreeRDP_DesktopWidth,NEW_W);
            freerdp_settings_set_uint32(s,FreeRDP_DesktopHeight,NEW_H);
            if(p->context->update->DesktopResize(p->context))fprintf(stderr,"QA_RESIZE %d %d\n",NEW_W,NEW_H);
            else fprintf(stderr,"QA_RESIZE 0 0\n");
        }
        /* Repaint only after the reactivation handshake has had time to finish. */
        if(g->phase==1 && GetTickCount()-g->t1>1200){
            g->phase=2;
            if(draw_new(p->context,PAINT_RESIZE))fprintf(stderr,"QA_DRAWN %d %d\n",NEW_W,NEW_H);
            else fprintf(stderr,"QA_DRAWN 0 0\n");
        }
    }
    p->Disconnect(p);
done:freerdp_peer_context_free(p);freerdp_peer_free(p);return TRUE;}
int main(int argc,char**argv){
    if(argc!=2)return 2;char *end=NULL;long port=strtol(argv[1],&end,10);if(!*argv[1]||*end||port<=1024||port>65535)return 2;
    WSADATA ws;if(WSAStartup(MAKEWORD(2,2),&ws)||!winpr_InitializeSSL(WINPR_SSL_INIT_DEFAULT))return 3;setvbuf(stderr,NULL,_IONBF,0);
    freerdp_listener*l=freerdp_listener_new();if(!l)return 3;l->PeerAccepted=serve;
    if(!l->Open(l,"127.0.0.1",(UINT16)port))return 4;fprintf(stderr,"QA_LISTEN 127.0.0.1\n");
    for(;;){HANDLE h[8];DWORD n=l->GetEventHandles(l,h,8);if(!n||WaitForMultipleObjects(n,h,FALSE,500)==WAIT_FAILED||!l->CheckFileDescriptor(l))break;}
    l->Close(l);freerdp_listener_free(l);WSACleanup();return 0;
}