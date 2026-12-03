"""Draw original Portico session artwork. Build tool only (Python + Pillow)."""
from pathlib import Path
from math import cos,sin,pi
from PIL import Image, ImageDraw, ImageColor
S=5
OUT=Path(__file__).resolve().parents[1]/'crates/portico-desktop/assets/session-icons.png'
def tile(i):
    im=Image.new('RGBA',(32*S,32*S)); d=ImageDraw.Draw(im); ink='#263442'; hi='#e9faff'; pale='#abecff'
    def xy(v):return tuple(round(x*S) for x in v)
    def col(s): return ImageColor.getrgb(s)
    def shape(kind,coords,a,b):
        mask=Image.new('L',im.size); md=ImageDraw.Draw(mask); xyv=xy(coords)
        def path(draw,fill,edge):
            if kind=='p':draw.polygon(xyv,fill=fill,outline=edge,width=S)
            elif kind=='e':draw.ellipse(xyv,fill=fill,outline=edge,width=S)
            else:draw.rounded_rectangle(xyv,radius=kind*S,fill=fill,outline=edge,width=S)
        path(md,255,None); top=min(coords[1::2]); bottom=max(coords[1::2]); ca,cb=col(a),col(b);layer=Image.new('RGB',im.size);ld=ImageDraw.Draw(layer)
        for y in range(im.height):
            f=min(1,max(0,(y/S-top)/max(1,bottom-top)));ld.line((0,y,im.width,y), fill=tuple(round(x*(1-f)+z*f) for x,z in zip(ca,cb)))
        im.paste(layer,(0,0),mask);path(d,None,ink)
    def rect(v,a,b,r=2):shape(r,v,a,b)
    def ell(v,a,b):shape('e',v,a,b)
    def poly(v,a,b):shape('p',v,a,b)
    def line(v,c,w=1.5):d.line(xy(v),fill=c,width=max(1,round(w*S)),joint='curve')
    def dot(x,y,c,r=1):d.ellipse(xy((x-r,y-r,x+r,y+r)),fill=c)
    def mon(a,b):
        rect((12,22,19,27),'#b8cacf','#596f81',1);rect((8,26,23,28),'#e2edf0','#778996',1);rect((2,4,29,23),'#eff4f6','#8297a4',3);rect((5,7,26,20),a,b,1);line((6,6,24,6),hi,0.8)
    def rack(v,a='#bccddb',b='#536b7d'):
        x,y,X,Y=v;rect(v,a,b);line((x+3,y+2,X-4,y+2),hi,.8);dot(X-4,(y+Y)/2,'#9bff91');line((x+3,Y-2,x+8,Y-2),'#344b62',1)
    def database(x,y,w,h,a,b):
        rect((x,y+3,x+w,y+h),a,b,3);ell((x,y,x+w,y+7),a,b);line((x+2,y+h*.63,x+w*.42,y+h*.70,x+w-2,y+h*.60),hi,.9)
    if i==0:mon('#21413b','#0b1c22');line((8,10,12,13,8,16),'#a6ff94',1.8);line((14,16,19,16),'#a6ff94');
    elif i==1:
        mon('#5ac4fc','#2153a5');poly((7,11,14,9,14,16,7,16),'#eefbff','#75c8ff');poly((16,9,23,8,23,16,16,16),'#d0f7ff','#60b6f4')
    elif i==2:rect((3,5,28,26),'#e0ad63','#856030');rect((5,8,26,23),'#433324','#251e18',1);line((8,11,11,14,8,17),'#ffd98b',2);line((14,18,20,18),'#ffce72',2)
    elif i==3:
        for y in (3,12,21):rack((5,y,27,y+8))
    elif i==4:database(5,3,22,25,'#c7abff','#6542a4')
    elif i==5:
        for x in (8,24):line((x,19,x,5),ink,2.4);dot(x,5,'#27a2a3',1.6)
        rack((2,17,29,26),'#7aded5','#177778');dot(9,22,'#fff093')
    elif i==6:
        rect((2,9,30,23),'#9cdcff','#41739c');line((4,11,27,11),hi,1)
        for x in (5,10,15,20,25):rect((x,15,x+3,19),'#334952','#102836',0)
    elif i==7:
        ell((3,2,29,28),'#92ebeb','#2785c0');poly((6,9,11,6,16,7,14,11,11,12,11,15,7,14),'#c4f090','#4da458');poly((13,16,21,15,22,19,18,25,15,24),'#c8ed8c','#54a367')
    elif i==8:
        pts=(3,21,3,17,6,14,9,14,10,10,14,7,18,7,22,10,23,14,26,14,29,17,29,21,26,24,7,24);poly(pts,'#e1f7ff','#69b6ea');line((6,17,9,16,12,16,13,12,16,10),hi,1.3)
    elif i==9:
        poly((4,7,16,2,28,7,26,18,22,24,16,29,10,25,6,18),'#6bdfad','#20826d');line((10,15,14,19,22,10),hi,2.8)
    elif i==10:
        poly((5,24,18,11,22,15,16,21,14,20,12,24,10,23,7,28,4,27),'#ffe280','#c48b22');ell((14,3,29,18),'#ffdf78','#d9981a');ell((20,7,25,12),'#647785','#3d4c61')
    elif i==11:
        ell((8,3,24,23),'#e0e6ea','#71838e');ell((12,7,20,18),'#58616c','#414854');rect((4,13,28,28),'#ffe397','#d58d28');dot(16,19,ink,2);line((16,19,16,24),ink,2)
    elif i==12:
        poly((7,5,24,5,29,20,28,26,3,26,3,20),'#c8dbed','#718ba3');rack((3,20,29,27));ell((10,8,21,16),'#d5e6f4','#85a2c2')
    elif i==13:
        database(4,4,19,22,'#91e0b5','#389976');poly((15,18,22,12,29,18,25,18,25,26,19,26,19,18),'#ffe582','#e19b21')
    elif i==14:
        line((16,11,16,16,7,16,7,20),ink,2);line((16,16,25,16,25,20),ink,2);rack((10,3,22,12));rack((1,19,14,27),'#99d6ff','#3e86b4');rack((18,19,30,27),'#99d6ff','#3e86b4')
    elif i==15:
        poly((3,9,16,3,29,9,16,16),'#ffd5a1','#ef9f51');poly((3,9,16,16,16,29,3,21),'#ffb966','#d1742c');poly((16,16,29,9,29,21,16,29),'#ec9949','#a95021')
    elif i==16:
        poly((11,3,21,3,20,6,19,6,19,13,28,25,27,28,5,28,4,25,13,13,13,6,11,6),'#d6fbff','#6ab9c5');poly((10,20,22,20,26,26,6,26),'#90e690','#329d84');dot(15,22,hi);dot(17,17,'#5daba8')
    elif i==17:
        rect((2,4,29,27),'#9687d2','#504885');line((10,11,6,16,10,20),hi,2);line((21,11,25,16,21,20),hi,2);line((18,10,14,21),'#fbd287',1.8)
    elif i==18:
        rect((2,6,29,25),'#ffe3a2','#df9a44');line((3,23,12,15),ink,1);line((28,23,19,15),ink,1);poly((3,7,28,7,16,18),'#fff4cf','#ffcc7b')
    elif i==19:
        rect((2,4,29,27),'#b7dfef','#669ec8');rect((5,10,26,24),'#f6fcff','#c6eff1',0);line((7,14,21,14),'#378b94',2);line((7,18,17,18),'#80bdba',2);dot(6,7,'#e57c73');dot(10,7,'#fbd77e')
    elif i==20:
        rect((3,3,28,28),'#426c81','#22394a');line((6,21,10,16,14,19,19,10,22,14,26,8),'#84f7ac',2);line((6,24,25,24),'#94b6c1',1)
    elif i==21:
        pts=[]
        for k in range(32):
            a=k*pi/16; rad=13 if k%4 in (1,2) else 10;pts.extend((16+rad*cos(a),16+rad*sin(a)))
        poly(tuple(pts),'#adc8d5','#59758c');ell((11,11,21,21),'#324751','#8196a3')
    elif i==22:
        pts=[]
        for k in range(10):
            a=k*pi/5-pi/2;rad=14 if not k%2 else 6.5;pts.extend((16+rad*cos(a),16+rad*sin(a)))
        poly(tuple(pts),'#fff2a1','#e3a331');line((9,13,14,12,16,7),'#fff6ca',1.3)
    elif i==23:
        rect((6,13,25,28),'#ffe3b5','#d8a86c',1);poly((2,15,16,3,30,15,26,17,16,9,6,17),'#ff9b80','#c95048');rect((13,18,19,28),'#82624e','#584940',0)
    return im.resize((48,48),Image.Resampling.LANCZOS)
if __name__=='__main__':
    atlas=Image.new('RGBA',(6*48,4*48));
    for i in range(24):atlas.paste(tile(i),((i%6)*48,(i//6)*48))
    atlas.save(OUT,optimize=True)
