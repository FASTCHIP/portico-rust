"""Regenerate the original Portico mark; optional artwork tool, not a build dependency."""
from pathlib import Path
from PIL import Image, ImageDraw
out = Path(__file__).resolve().parents[1] / 'crates/portico-desktop/assets'
im = Image.new('RGBA',(512,512)); d=ImageDraw.Draw(im)
d.rounded_rectangle((24,26,488,488),radius=103,fill='#0f2735',outline='#72d3d5',width=11)
# An open portal (P) and a terminal cursor. No font or external artwork.
d.polygon([(110,381),(110,119),(303,119),(375,185),(375,247),(306,312),(198,312),(198,250),(281,250),(311,222),(311,207),(278,177),(174,177),(174,381)], fill='#64ead1')
d.line([(122,128),(298,128),(353,179)],fill='#baffed',width=7)
d.rounded_rectangle((263,350,399,385),radius=7,fill='#ffbf5b')
im=im.resize((256,256),Image.Resampling.LANCZOS);im.save(out/'portico.png');im.save(out/'portico.ico',sizes=[(n,n) for n in (16,20,24,32,40,48,64,96,128,256)])
