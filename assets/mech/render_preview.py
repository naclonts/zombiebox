"""Offline orthographic previews of the actual GLB geometry; no external renderer needed."""
from pathlib import Path
import numpy as np, trimesh as tm
from PIL import Image, ImageDraw, ImageFont, ImageFilter
P=Path(__file__).resolve().parent
FONT='/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf'
BOLD='/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf'

def render(name, size=(650,740), direction=(4,2.1,7), pad=.14):
 scene=tm.load(P/name,force='scene',process=False); w,h=size
 d=np.array(direction,dtype=float);d/=np.linalg.norm(d);right=np.cross([0,1,0],d);right/=np.linalg.norm(right);up=np.cross(d,right); basis=np.stack([right,up,d],axis=1)
 items=[];allv=[]
 for node in scene.graph.nodes_geometry:
  M,g=scene.graph[node];m=scene.geometry[g];v=tm.transform_points(m.vertices,M);q=v@basis;allv.append(q)
  normal=m.face_normals@M[:3,:3].T;mat=m.visual.material;col=np.array(mat.baseColorFactor[:3])/255.;col=np.power(col,1/2.2)
  e=mat.emissiveFactor; light=np.array([-.45,.85,.55]);light/=np.linalg.norm(light)
  nd=np.maximum(0,normal@light);fill=np.maximum(0,normal@d);shade=.26+.58*nd+.20*fill
  colors=np.clip(col[None,:]*shade[:,None],0,1)
  if e is not None and max(e)>0: colors[:]=np.clip(np.array(e)**.45*.9+.1,0,1)
  tex=getattr(mat,"baseColorTexture",None); uv=getattr(m.visual,"uv",None); items.append((q,m.faces,colors,e,np.array(tex.convert("RGB"))/255. if tex is not None else None,uv))
 allv=np.concatenate(allv);lo=allv.min(0);hi=allv.max(0);ctr=(lo+hi)/2;sc=min(w/(hi[0]-lo[0]),h/(hi[1]-lo[1]))*(1-pad)
 # dark studio gradient
 yy=np.arange(h)[:,None,None]/h; bg=np.zeros((h,w,3),np.float32)+np.array([.14,.17,.19])[None,None,:]*(1-yy*.55)
 zbuf=np.full((h,w),-np.inf);em=np.zeros((h,w,3),np.float32)
 for v,faces,colors,e,tex,uv in items:
  q=v.copy();q[:,0]=(v[:,0]-ctr[0])*sc+w/2;q[:,1]=-(v[:,1]-ctr[1])*sc+h/2
  for f,c in zip(faces,colors):
   a,b,c2=q[f];xmin=max(0,int(np.floor(min(a[0],b[0],c2[0]))));xmax=min(w-1,int(np.ceil(max(a[0],b[0],c2[0]))));ymin=max(0,int(np.floor(min(a[1],b[1],c2[1]))));ymax=min(h-1,int(np.ceil(max(a[1],b[1],c2[1]))));
   if xmax<xmin or ymax<ymin:continue
   v0=b-a;v1=c2-a;den=v0[0]*v1[1]-v0[1]*v1[0]
   if abs(den)<1e-7:continue
   x,y=np.meshgrid(np.arange(xmin,xmax+1)+.5,np.arange(ymin,ymax+1)+.5);dx=x-a[0];dy=y-a[1];s=(dx*v1[1]-dy*v1[0])/den;t=(v0[0]*dy-v0[1]*dx)/den;z=a[2]+s*v0[2]+t*v1[2]
   sl=np.s_[ymin:ymax+1,xmin:xmax+1];mask=(s>=-1e-6)&(t>=-1e-6)&(s+t<=1.000001)&(z>zbuf[sl]);zbuf[sl][mask]=z[mask];
   if tex is not None and uv is not None:
    ua,ub,uc=uv[f]; u=ua[None,None,:]+s[:,:,None]*(ub-ua)+t[:,:,None]*(uc-ua); ix=(u[:,:,0]%1*tex.shape[1]).astype(int); iy=((1-u[:,:,1])%1*tex.shape[0]).astype(int); bg[sl][mask]=(c[None,None,:]*tex[iy,ix]**.75)[mask]
   else:bg[sl][mask]=c
   em[sl][mask]=np.array(e) if e is not None else 0
 out=Image.fromarray(np.uint8(np.clip(bg,0,1)*255));bloom=Image.fromarray(np.uint8(np.clip(em,0,1)*255)).filter(ImageFilter.GaussianBlur(5));out=Image.fromarray(np.uint8(np.clip(np.array(out,dtype=float)+np.array(bloom)*.48,0,255)));return out

if __name__=='__main__':
 canvas=Image.new('RGB',(1400,1040),(19,24,27));dr=ImageDraw.Draw(canvas);dr.text((38,24),'ZOMBIEBOX  /  GRIMDARK WALKER',font=ImageFont.truetype(BOLD,32),fill=(232,230,219));dr.text((39,67),'Actual exported geometry  •  11,100 triangles with top pod  •  emissive status lights',font=ImageFont.truetype(FONT,19),fill=(156,169,175))
 for i,(direction,label) in enumerate([((4,1.5,7),'FRONT / 3⁄4'),((-4,1.1,-7),'REAR / 3⁄4')]):
  im=render('mech_heavy.glb',(654,630),direction);canvas.paste(im,(38+i*670,106));dr.text((52+i*670,112),label,font=ImageFont.truetype(BOLD,15),fill=(185,192,189))
 for i,(k,label) in enumerate([('power_fist','POWER FIST'),('gatling','ROTARY GATLING'),('rocket_launcher','ROCKET POD'),('flamethrower','FLAMETHROWER')]):
  x=38+i*335;im=render('arm_'+k+'.glb',(319,243),(4,2,7),.23);canvas.paste(im,(x,750));dr.text((x+10,1001),label,font=ImageFont.truetype(BOLD,17),fill=(227,226,215))
 canvas.save(P/'mech_preview.png')
