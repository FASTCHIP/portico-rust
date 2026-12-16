"""Generate PTSR artwork with Pillow. No external fonts or images."""
from pathlib import Path
from PIL import Image,ImageDraw
out=Path(__file__).resolve().parents[1]/'crates/ptsr-desktop/assets'
paths=[('#F4FAFF',42,[(93,151),(196,240),(93,329)]),('#2CE4CC',28,[(190,346),(247,346),(277,137),(314,379),(341,269),(364,318),(385,304),(401,310),(438,310)])]
svg='<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512"><title>PTSR</title><rect x="8" y="8" width="496" height="496" rx="110" fill="#18212D" stroke="#35455A" stroke-width="8"/>'
im=Image.new('RGBA',(2048,2048));d=ImageDraw.Draw(im);d.rounded_rectangle((16,16,2031,2031),radius=456,fill='#18212D',outline='#35455A',width=32)
for color,width,points in paths:
    svg+=f'<polyline fill="none" stroke="{color}" stroke-linejoin="round" stroke-linecap="round" stroke-width="{width}" points="'+ ' '.join(f'{x},{y}' for x,y in points)+'"/>'
    d.line([(4*x,4*y) for x,y in points],fill=color,width=width*4,joint='curve')
    for x,y in points:d.ellipse((4*x-2*width,4*y-2*width,4*x+2*width,4*y+2*width),fill=color)
(out/'ptsr.svg').write_text(svg+'</svg>\n',encoding='utf8',newline='\n')
small=im.resize((256,256),Image.Resampling.LANCZOS);small.save(out/'ptsr.png');small.save(out/'ptsr.ico',sizes=[(n,n) for n in (16,20,24,32,40,48,64,96,128,256)])
