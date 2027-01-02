# Draws the right pattern in the right sizes. The model then makes it look real.
import numpy as np, random
from PIL import Image, ImageDraw, ImageFilter
N=1024; random.seed(4); rng=np.random.default_rng(4)
def tile(rows,cols,half,base,vary,joint,gap,name,jitter=0,offsets=None,round_=0,shade=0):
    im=Image.new('RGB',(N,N),joint); d=ImageDraw.Draw(im); h=N/rows
    for r in range(rows):
        off=(0.5*(r%2) if half else (random.random() if offsets is None else offsets[r%len(offsets)]))
        edges=[(c+off+(random.uniform(-jitter,jitter))) *N/cols for c in range(cols)]; edges.append(edges[0]+N)
        for a,b in zip(edges,edges[1:]):
            k=random.uniform(-1,1); w=random.uniform(-.25,.25)
            col=tuple(int(np.clip(x+vary*(k+w*(i-1)),0,255)) for i,x in enumerate(base))
            for s in (-N,0,N): d.rounded_rectangle([a+s+gap/2,r*h+gap/2,b+s-gap/2,(r+1)*h-gap/2],round_,fill=col)
    a=np.asarray(im).astype(float)
    if shade: # each row is darker just below the one above
        y=(np.arange(N)%h)/h; a*= (1-shade*np.exp(-y*9))[:,None,None]
    low=rng.normal(size=(8,8)); low=np.asarray(Image.fromarray(np.tile(low,(3,3)).astype('f4')).resize((3*N,3*N),3))[N:2*N,N:2*N]
    a=a*(1+0.07*low[...,None])+rng.normal(size=(N,N,1))*7
    Image.fromarray(np.clip(a,0,255).astype('u1')).filter(ImageFilter.GaussianBlur(.8)).save(f'guide-{name}.png')
tile(20,10,True,(92,88,84),16,(60,52,42),7,'street',.10,round_=7)
tile(16,1,False,(200,195,184),5,(70,64,56),3,'boards',shade=.45)
tile(12,2,False,(118,104,90),15,(28,24,20),4,'party')
tile(32,12,True,(142,72,54),17,(176,164,146),6,'brick',.02,round_=2)
tile(14,14,False,(104,93,82),18,(30,27,24),3,'roof',.28,shade=.6)
tile(14,2,False,(134,124,110),13,(34,29,24),5,'walk')
tile(5,3,True,(146,134,114),8,(92,84,72),5,'stone',.03)
def cloud(size,seed):
    r=np.random.default_rng(seed).normal(size=(size,size)); k=3*N//(size*3)
    big=np.asarray(Image.fromarray(np.tile(r,(3,3)).astype('f4')).resize((3*N,3*N),3)); return big[N:2*N,N:2*N]
def strew(name,base,noise,strokes):
    a=np.array(base,float)+sum(w*cloud(s,s+7)[...,None] for s,w in noise)*np.array([1,.9,.7])
    im=Image.fromarray(np.clip(a,0,255).astype('u1')); d=ImageDraw.Draw(im); import math
    for count,long,width,colors,flat in strokes:
        for _ in range(count):
            x,y=random.random()*N,random.random()*N; t=random.random()*math.pi*2; l=long*random.uniform(.4,1)
            f=random.uniform(.75,1.2); c=tuple(int(min(255,v*f)) for v in random.choice(colors))
            for ox in (-N,0,N):
                for oy in (-N,0,N):
                    if -60<x+ox<N+60 and -60<y+oy<N+60:
                        if flat: d.ellipse([x+ox-l,y+oy-l*.8,x+ox+l,y+oy+l*.8],fill=c)
                        else: d.line([x+ox,y+oy,x+ox+math.cos(t)*l,y+oy+math.sin(t)*l],fill=c,width=width)
    im.filter(ImageFilter.GaussianBlur(.7)).save(f'guide-{name}.png')
straw=[(176,154,104),(150,128,82),(196,176,128),(122,104,66)]; green=[(98,104,56),(118,120,66)]
strew('grass',(112,98,60),[(8,10),(64,9),(256,8)],[(16000,34,2,straw+straw+green,False),(9000,26,2,straw+green[:1],False)])
strew('earth',(132,112,84),[(8,8),(32,7),(128,8),(512,9)],[(1500,4,1,[(150,136,112),(104,92,74),(168,156,136)],True),(260,9,1,[(128,116,98),(150,140,122)],True),(700,26,2,[(170,150,106),(120,102,70)],False)])
# A shop behind glass: shelves with jars, tins, boxes and hats, 7.4 metres wide and 3.7 high. The
# picture is square, so everything in it is half as wide as it is in the shop.
im=Image.new('RGB',(N,N),(22,17,13)); d=ImageDraw.Draw(im); random.seed(9)
goods=[(120,84,52),(92,72,52),(150,132,100),(74,84,74),(108,52,38),(86,92,98),(168,150,112),(60,46,36)]
for y,h in ((330,95),(520,110),(720,120)):
    x=0
    while x<N-14:
        w=random.randint(14,34); k=random.random(); t=int(h*random.uniform(.35,.85)); c=random.choice(goods); w=min(w,N-x-2)
        if k<.42: d.rounded_rectangle([x,y-t,x+w,y],5,fill=c); d.rectangle([x+w*.25,y-t-8,x+w*.75,y-t],fill=tuple(v//2 for v in c))
        elif k<.8: d.rectangle([x,y-t,x+w,y],fill=c); d.rectangle([x,y-t*.7,x+w,y-t*.35],fill=tuple(min(255,int(v*1.35)) for v in c))
        elif k<.9: d.ellipse([x-4,y-14,x+w+4,y-4],fill=c); d.ellipse([x+4,y-34,x+w-4,y-6],fill=c)
        x+=w+random.randint(2,16)
    d.rectangle([0,y,N,y+11],fill=(98,70,44)); d.rectangle([0,y+11,N,y+20],fill=(38,27,18))
for x in (0,256,512,768): d.rectangle([x,200,x+9,1000],fill=(84,60,38))
x=0
while x<N-50:
    w=random.randint(40,70); t=random.randint(70,150); c=random.choice(goods); d.rounded_rectangle([x,985-t,x+w,985],8,fill=c)
    for q in (.2,.8): d.rectangle([x,985-t*q-4,x+w,985-t*q+3],fill=(40,34,30))
    x+=w+random.randint(8,60)
d.rectangle([0,985,N,N],fill=(96,68,42))
im.filter(ImageFilter.GaussianBlur(1)).save('guide-shop.png')
