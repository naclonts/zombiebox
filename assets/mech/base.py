"""Build a modular low-poly mech. Requires numpy and trimesh. glTF: meters, +Y up, +Z forward."""
from pathlib import Path
import numpy as np
import trimesh as tm
from trimesh.visual.material import PBRMaterial
from trimesh.visual import TextureVisuals
from collections import defaultdict

OUT=Path(__file__).resolve().parent
PALETTE={
 'bone':([.57,.51,.40,1],.45,.72,None), 'bone_light':([.72,.65,.51,1],.36,.74,None),
 'red':([.30,.065,.045,1],.5,.65,None),'red_light':([.44,.105,.075,1],.4,.65,None),
 'iron':([.12,.14,.145,1],.82,.45,None),'steel':([.26,.28,.27,1],.78,.48,None),
 'rubber':([.045,.052,.055,1],.12,.87,None),'brass':([.36,.25,.13,1],.72,.54,None),
 'black':([.015,.021,.023,1],.15,.8,None),
 'glow_red':([.85,.025,.035,1],.15,.35,[1,.018,.025]),
 'glow_green':([.035,.86,.22,1],.15,.35,[.025,1,.19]),
 'glow_amber':([.95,.35,.06,1],.15,.35,[1,.28,.025]),
}
# Trimesh baseColorFactor accepts byte colors or float values in 0..1.
MATS={k:PBRMaterial(name=k,baseColorFactor=c,metallicFactor=m,roughnessFactor=r,emissiveFactor=e) for k,(c,m,r,e) in PALETTE.items()}

def T(p):
 a=np.eye(4);a[:3,3]=p;return a

def rot(axis,theta): return tm.transformations.rotation_matrix(theta,axis)

def bevel_mesh(size,b=.03):
 h=np.array(size)/2;b=min(b,min(h)*.45)
 # truncated cuboid, clean flat armor facets
 pts=[]
 for x in [-1,1]:
  for y in [-1,1]:
   for z in [-1,1]:
    s=np.array([x,y,z]);
    for i in range(3):
     p=h-b;p=p.copy();p[i]=h[i];pts.append(p*s)
 return tm.convex.convex_hull(pts)

def taper(bottom,top,height):
 pts=[[x*w/2,y*height/2,z*d/2] for y,(w,d) in [(-1,bottom),(1,top)] for x in [-1,1] for z in [-1,1]]
 return tm.convex.convex_hull(pts)

class Build:
 def __init__(self): self.nodes={'world':(None,np.eye(4))};self.parts=defaultdict(list)
 def node(self,n,parent='world',p=(0,0,0),matrix=None): self.nodes[n]=(parent,T(p) if matrix is None else matrix);return n
 def put(self,n,mat,mesh,p=(0,0,0),R=None):
  mesh.apply_transform(T(p) @ (np.eye(4) if R is None else R));self.parts[n,mat].append(mesh)
 def box(self,n,m,p,s,b=.025,R=None): self.put(n,m,bevel_mesh(s,b) if b else tm.creation.box(s),p,R)
 def wedge(self,n,m,p,bottom,top,h,R=None): self.put(n,m,taper(bottom,top,h),p,R)
 def cyl(self,n,m,a,b,r,sections=10,r2=None):
  a=np.array(a);b=np.array(b);d=b-a;L=np.linalg.norm(d)
  if r2 is None: mesh=tm.creation.cylinder(radius=r,height=L,sections=sections)
  else:
   pts=[[rad*np.cos(ang),rad*np.sin(ang),z] for rad,z in [(r,-L/2),(r2,L/2)] for ang in np.arange(sections)*2*np.pi/sections];mesh=tm.convex.convex_hull(pts)
  self.put(n,m,mesh,(a+b)/2,tm.geometry.align_vectors([0,0,1],d/L))
 def bolt(self,n,p,r=.025,axis=(0,0,1),m='steel'):
  self.cyl(n,m,np.array(p)-np.array(axis)*.007,np.array(p)+np.array(axis)*.012,r,6)
 def lamp(self,n,p,color='glow_red',s=(.12,.075,.035)):
  self.box(n,'black',p,(s[0]+.045,s[1]+.045,s[2]+.03),.015)
  self.box(n,color,(p[0],p[1],p[2]+.024),s,.009)
 def export(self,name,mobile=False):
  scene=tm.Scene(base_frame='world')
  for n,(parent,M) in self.nodes.items():
   if parent is not None: scene.graph.update(frame_to=n,frame_from=parent,matrix=M)
  groups=defaultdict(list)
  for (n,m),parts in self.parts.items():
   groups[n, 'painted' if mobile and not m.startswith('glow_') else m].extend((p,m) for p in parts)
  for (n,m),entries in groups.items():
   mesh=tm.util.concatenate([p for p,_ in entries])
   # preserve faceted normals without exploding all coplanar triangles unnecessarily
   # split normals at armor creases for crisp flat shading; glTF defaults to smooth if absent.
   # Each original face is represented by 3 vertices with explicit face normal.
   v=mesh.vertices[mesh.faces].reshape(-1,3); f=np.arange(len(v)).reshape(-1,3)
   mesh=tm.Trimesh(vertices=v,faces=f,vertex_normals=np.repeat(mesh.face_normals,3,axis=0),process=False)
   if m=='painted':
    mesh.visual=TextureVisuals(material=PBRMaterial(name='painted',baseColorFactor=[1.,1.,1.,1.],metallicFactor=.35,roughnessFactor=.72))
    mesh.visual.vertex_attributes['color']=np.concatenate([np.tile(MATS[k].baseColorFactor,(len(p.faces)*3,1)) for p,k in entries]).astype(np.uint8)
   else: mesh.visual=TextureVisuals(material=MATS[m])
   g=f'{n}__{m}'
   scene.add_geometry(mesh,node_name=g,geom_name=g,parent_node_name=n,transform=np.eye(4))
  path=OUT/name;path.write_bytes(tm.exchange.gltf.export_glb(scene,include_normals=True));print(name, sum(len(x.faces) for x in scene.geometry.values()),'triangles',len(scene.geometry),'primitives',path.stat().st_size);return scene

def body(b):
 n=b.node('mech_root'); p=b.node('pelvis',n,(0,1.51,0));
 b.box(p,'iron',(0,0,0),(.83,.41,.63),.07)
 b.box(p,'bone',(0,-.03,.35),(.44,.33,.20),.04)
 b.box(p,'red',(0,.07,.462),(.29,.09,.025),.008)
 b.cyl(p,'steel',(0,.13,0),(0,.35,0),.36,12)
 t=b.node('torso',p,(0,.28,0));
 b.box(t,'iron',(0,.42,-.025),(1.30,.99,.86),.12)
 b.wedge(t,'bone',(0,.45,.37),(.91,.32),(1.36,.43),.82)
 b.box(t,'bone_light',(0,.68,.61),(1.06,.36,.15),.045,rot((1,0,0),-.12))
 b.box(t,'iron',(0,.84,.57),(.86,.18,.20),.035)
 b.box(t,'black',(0,.85,.683),(.65,.10,.035),.012)
 b.box(t,'glow_red',(-.125,.85,.707),(.22,.045,.015),.006)
 b.box(t,'glow_green',(.125,.85,.707),(.16,.045,.015),.006)
 b.box(t,'red',(0,.43,.61),(.16,.23,.04),.012)
 b.box(t,'steel',(0,.40,.641),(.085,.12,.02),.006)
 b.box(t,'iron',(0,.10,.53),(.40,.20,.15),.025)
 for i in range(3): b.box(t,'steel',(0,.035+i*.06,.622),(.29,.026,.025),.004)
 for s in [-1,1]:
  b.box(t,'bone',(s*.63,.39,.21),(.29,.58,.57),.055,rot((0,0,1),s*.12))
  b.lamp(t,(s*.47,.22,.56),'glow_red' if s<0 else 'glow_green',(.12,.10,.035))
  for x in [.36,.52]:
   for y in [.55,.76]: b.bolt(t,(s*x,y,.70),.022)
  b.box(t,'red',(s*.69,.66,.05),(.16,.30,.48),.025)
  b.cyl(t,'steel',(s*.63,.57,0),(s*.81,.57,0),.24,12)
  b.cyl(t,'black',(s*.79,.57,0),(s*.85,.57,0),.16,12)
  b.node('socket_L' if s<0 else 'socket_R',t,(s*.87,.57,0))
  b.box(t,'iron',(s*.39,.52,-.58),(.39,.75,.31),.045)
  b.box(t,'red',(s*.39,.53,-.77),(.30,.57,.12),.03)
  for i in range(3): b.box(t,'steel',(s*.39,.36+i*.13,-.845),(.24,.042,.04),.006)
  b.cyl(t,'brass',(s*.49,.84,-.62),(s*.49,1.09,-.62),.085,8)
  b.cyl(t,'black',(s*.49,1.05,-.62),(s*.49,1.15,-.62),.075,8)
 # shoulder pack and head
 h=b.node('sensor_head',t,(0,1.0,.12));
 b.box(h,'iron',(0,.10,0),(.51,.30,.39),.045)
 b.box(h,'bone',(0,.21,.025),(.55,.095,.44),.018)
 b.box(h,'black',(0,.10,.21),(.41,.19,.05),.015)
 for x,col in [(-.108,'glow_red'),(.108,'glow_green')]:
  b.cyl(h,'steel',(x,.10,.22),(x,.10,.26),.081,10)
  b.cyl(h,col,(x,.10,.265),(x,.10,.28),.054,10)
 for s in [-1,1]:
  b.cyl(t,'iron',(s*.34,1.0,-.23),(s*.34,1.15,-.23),.055,8)
  b.cyl(t,'steel',(s*.34,1.14,-.23),(s*.34,1.40 if s>0 else 1.49,-.23),.022,6)
  b.cyl(t,'red',(s*.34,1.40 if s>0 else 1.49,-.23),(s*.34,1.46 if s>0 else 1.55,-.23),.021,6)
 # legs are straight in bind pose, with offset shin/foot and obvious pivot points
 for s,side in [(-1,'L'),(1,'R')]:
  hip=b.node('hip_'+side,p,(s*.43,-.07,0))
  b.cyl(hip,'iron',(-.24,0,0),(.24,0,0),.235,12)
  b.cyl(hip,'steel',(s*.24,0,0),(s*.28,0,0),.16,10)
  b.box(hip,'iron',(0,-.32,.055),(.38,.65,.42),.05)
  b.wedge(hip,'bone',(0,-.29,.23),(.40,.24),(.55,.34),.49)
  b.box(hip,'red',(s*.11,-.20,.415),(.15,.28,.035),.01)
  for x in [-.14,.14]: b.bolt(hip,(x,-.44,.38),.023)
  k=b.node('knee_'+side,hip,(0,-.62,.055))
  b.cyl(k,'iron',(-.255,0,0),(.255,0,0),.22,12)
  b.cyl(k,'steel',(s*.25,0,0),(s*.295,0,0),.14,10)
  b.box(k,'bone',(0,-.05,.20),(.40,.28,.20),.035)
  b.box(k,'iron',(0,-.33,-.08),(.37,.52,.38),.035)
  b.wedge(k,'bone',(0,-.36,.075),(.55,.38),(.42,.33),.45)
  b.box(k,'red',(0,-.34,.29),(.30,.22,.04),.016)
  for x in [-.15,.15]: b.bolt(k,(x,-.50,.27),.025)
  for x in [-.19,.19]:
   b.cyl(k,'steel',(x,-.15,-.19),(x,-.50,-.27),.045,8)
   b.cyl(k,'brass',(x,-.32,-.23),(x,-.57,-.28),.063,8)
  a=b.node('ankle_'+side,k,(0,-.57,-.045))
  b.cyl(a,'iron',(-.25,0,0),(.25,0,0),.17,10)
  b.box(a,'rubber',(0,-.165,.13),(.60,.17,.84),.035)
  b.wedge(a,'iron',(0,-.075,.15),(.61,.82),(.47,.56),.25)
  b.box(a,'bone',(0,-.055,.39),(.48,.16,.26),.035)
  b.box(a,'steel',(0,-.175,.48),(.46,.07,.22),.012)
  for x in [-.22,.22]: b.box(a,'steel',(x,-.105,-.17),(.13,.13,.26),.012)
 return n

def arm(b,kind,parent='world',prefix='arm',side=1):
 # All 4 modules have the same origin and orientation. side is used only for cosmetic asymmetry.
 a=b.node(prefix,parent)
 b.cyl(a,'iron',(-.22,0,0),(.22,0,0),.22,12)
 b.box(a,'iron',(0,-.16,0),(.39,.53,.46),.05)
 b.box(a,'bone',(0,.02,.035),(.54,.39,.59),.07)
 b.box(a,'red',(0,.025,.354),(.33,.27,.065),.025)
 b.box(a,'bone_light',(0,.14,.397),(.19,.055,.018),.005)
 for x in [-.13,.13]: b.bolt(a,(x,-.06,.40),.021)
 b.box(a,'steel',(0,-.31,.12),(.27,.29,.19),.025)
 e=b.node(prefix+'_elbow',a,(0,-.42,.03))
 b.cyl(e,'iron',(-.22,0,0),(.22,0,0),.17,10)
 b.cyl(e,'steel',(-.25,0,0),(-.22,0,0),.10,10)
 b.cyl(e,'steel',(.22,0,0),(.25,0,0),.10,10)
 if kind=='power_fist':
  b.box(e,'iron',(0,-.23,.06),(.38,.45,.37),.055)
  b.box(e,'bone',(0,-.24,.20),(.42,.33,.23),.04)
  b.box(e,'red',(0,-.28,.34),(.29,.19,.06),.02)
  b.lamp(e,(0,-.27,.389),'glow_red',(.13,.055,.02))
  w=b.node(prefix+'_wrist',e,(0,-.45,.04))
  b.box(w,'steel',(0,-.10,.045),(.44,.28,.33),.035)
  for i in range(4):
   x=(i-1.5)*.107
   b.box(w,'iron',(x,-.24,.11),(.09,.19,.21),.014)
   b.box(w,'steel',(x,-.25,.226),(.085,.12,.055),.009)
  b.box(w,'iron',(-side*.235,-.10,.10),(.13,.25,.18),.025,rot((0,0,1),side*.25))
  b.node(prefix+'_strike',w,(0,-.34,.22))
 elif kind=='gatling':
  b.box(e,'iron',(0,-.13,.18),(.43,.38,.58),.05)
  b.box(e,'bone',(0,-.04,.15),(.46,.20,.48),.035)
  b.box(e,'red',(0,-.10,.48),(.37,.26,.10),.025)
  b.lamp(e,(0,.025,.46),'glow_green',(.11,.045,.025))
  b.cyl(e,'steel',(0,-.14,.43),(0,-.14,.58),.19,12)
  r=b.node(prefix+'_barrel_spin',e,(0,-.14,.56))
  b.cyl(r,'iron',(0,0,0),(0,0,.75),.057,8)
  for i in range(6):
   ang=i*np.pi/3;x=.12*np.cos(ang);y=.12*np.sin(ang)
   b.cyl(r,'steel',(x,y,0),(x,y,.78),.040,8)
   b.cyl(r,'iron',(x,y,.72),(x,y,.80),.051,8)
   b.cyl(r,'black',(x,y,.799),(x,y,.804),.028,8)
  for z in [.11,.57]: b.cyl(r,'iron',(0,0,z),(0,0,z+.065),.182,12)
  b.node(prefix+'_muzzle',e,(0,-.14,1.365))
 elif kind=='rocket_launcher':
  b.box(e,'iron',(0,-.11,.22),(.50,.44,.65),.06)
  b.box(e,'bone',(0,-.11,.24),(.57,.51,.58),.045)
  b.box(e,'red',(0,-.11,.55),(.53,.46,.10),.025)
  for x in [-.12,.12]:
   for y in [-.22,.00]:
    b.cyl(e,'steel',(x,y,.59),(x,y,.68),.103,12)
    b.cyl(e,'black',(x,y,.679),(x,y,.683),.077,12)
    b.cyl(e,'iron',(x,y,.684),(x,y,.69),.048,10)
  b.lamp(e,(0,.175,.43),'glow_red',(.17,.055,.025))
  for i,(x,y) in enumerate([(-.12,-.22),(.12,-.22),(-.12,0),(.12,0)]): b.node(prefix+'_muzzle_'+str(i),e,(x,y,.69))
 elif kind=='flamethrower':
  b.box(e,'iron',(0,-.10,.15),(.37,.36,.48),.035)
  b.box(e,'bone',(0,.015,.18),(.42,.18,.43),.035)
  for x in [-.21,.21]:
   b.cyl(e,'red',(x,-.20,-.15),(x,-.20,.27),.115,10)
   b.cyl(e,'steel',(x,-.20,.25),(x,-.20,.31),.09,10)
   b.cyl(e,'iron',(x,-.20,-.16),(x,-.20,-.09),.12,10)
  b.cyl(e,'steel',(0,-.13,.36),(0,-.13,.82),.10,10)
  b.cyl(e,'iron',(0,-.13,.72),(0,-.13,.97),.14,12,r2=.11)
  b.cyl(e,'black',(0,-.13,.968),(0,-.13,.975),.078,12)
  b.cyl(e,'brass',(0,-.245,.70),(0,-.245,.92),.035,8)
  b.cyl(e,'glow_amber',(0,-.245,.917),(0,-.245,.945),.025,8)
  b.lamp(e,(0,.03,.41),'glow_green',(.14,.045,.025))
  b.node(prefix+'_muzzle',e,(0,-.13,.975))
 else: raise ValueError(kind)
 return a

if __name__=='__main__':
 for mobile in [False,True]:
  folder=OUT/'mobile' if mobile else OUT
  folder.mkdir(exist_ok=True)
  b=Build();body(b);b.export(folder/'mech_body.glb',mobile)
  for k in ['power_fist','gatling','rocket_launcher','flamethrower']:
   b=Build();arm(b,k,side=-1);b.export(folder/('arm_'+k+'.glb'),mobile)
  b=Build();body(b);arm(b,'power_fist','socket_L','arm_L',-1);arm(b,'gatling','socket_R','arm_R');b.export(folder/'mech_assembled.glb',mobile)
