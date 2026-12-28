import cairocffi as C, math, io
from PIL import Image, ImageFilter
def lin(x0,y0,x1,y1,st):
    g=C.LinearGradient(x0,y0,x1,y1)
    for o,c in st: g.add_color_stop_rgba(o,*[int(c[i:i+2],16)/255 for i in (1,3,5)],1 if len(c)<8 else int(c[7:9],16)/255)
    return g
def draw(n):
    S=1024; sf=C.ImageSurface(C.FORMAT_ARGB32,S,S); c=C.Context(sf); small=n<=24
    cx=cy=512; R=490
    def circ(r,x=cx,y=cy): c.new_path(); c.arc(x,y,r,0,2*math.pi)
    # outer ring
    circ(R); c.set_source(lin(120,60,900,980,[(0,'#5ef0ff'),(.45,'#4b7bff'),(1,'#8b3dff')])); c.fill()
    circ(R-26); c.set_source(lin(150,900,850,120,[(0,'#4f2bd6'),(1,'#36c6ff')])); c.fill()
    r=330 if not small else 372
    circ(r+34); c.set_source_rgba(.03,.04,.16,1); c.fill()
    if not small:
        for k in range(8):
            a=math.pi/8+k*math.pi/4; x=cx+math.cos(a)*414;y=cy+math.sin(a)*414
            circ(25,x+3,y+6); c.set_source_rgba(.05,.05,.3,.45); c.fill()
            circ(25,x,y); c.set_source(lin(x-20,y-24,x+16,y+24,[(0,'#ffffff'),(1,'#9ab4ff')])); c.fill()
    # view
    c.save(); circ(r); c.clip()
    c.set_source(lin(0,cy-r,0,cy+r,[(0,'#120a3a'),(.42,'#5b2a9e'),(.62,'#ff6f91'),(.72,'#ffc27a')])); c.paint()
    if n>=48:
        for x,y,q in [(330,330,7),(420,262,5),(610,250,6),(700,350,7),(520,330,4),(290,440,5),(740,455,5),(640,400,4)]:
            circ(q,x,y); c.set_source_rgba(1,1,1,.9); c.fill()
    sr=128 if not small else 160
    circ(sr,512,560); c.set_source(lin(0,430,0,690,[(0,'#fff6c8'),(1,'#ff9a5a')])); c.fill()
    def wave(y,amp,ph,wl,st):
        c.new_path(); c.move_to(0,S)
        for x in range(0,S+1,8): c.line_to(x,y+amp*math.sin(2*math.pi*(x/wl)+ph))
        c.line_to(S,S); c.close_path(); c.set_source(lin(0,y,0,cy+r,st)); c.fill()
    if small:
        wave(600,34,.4,520,[(0,'#19d3ff'),(1,'#0b3fae')])
    else:
        wave(590,20,.3,330,[(0,'#2ee6ff'),(1,'#1b6fe0')]); wave(660,24,2.2,400,[(0,'#1597f0'),(1,'#123fae')]); wave(742,26,4.4,470,[(0,'#1450c8'),(1,'#0a1f6b')])
    # glass shine
    if not small:
        c.new_path(); c.arc(cx,cy,r-36,math.pi*1.06,math.pi*1.42); c.set_line_width(26); c.set_line_cap(C.LINE_CAP_ROUND); c.set_source_rgba(1,1,1,.55); c.stroke()
    c.restore()
    b=io.BytesIO(); sf.write_to_png(b); return Image.open(b).convert('RGBA').resize((n,n),Image.LANCZOS)
if __name__=='__main__':
    sizes=(256,128,64,48,32,24,20,16); ims=[draw(n) for n in sizes]
    ims[0].save('app.ico',append_images=ims[1:],sizes=[(n,n) for n in sizes]); draw(1024).save('icon.png')
