"""Original stylized hard-surface game mesh. Python: numpy scipy trimesh pillow."""
from base import *
from PIL import Image, ImageDraw
from scipy.ndimage import gaussian_filter
OUT=Path(__file__).resolve().parent
PALETTE.update({'bone':([.49,.43,.32,1],.25,.79,None),'bone_light':([.64,.57,.44,1],.24,.75,None),'red':([.27,.053,.038,1],.30,.78,None),'red_light':([.38,.09,.06,1],.30,.76,None),'iron':([.075,.085,.087,1],.66,.63,None),'steel':([.22,.23,.22,1],.75,.54,None),'rubber':([.026,.029,.027,1],.05,.9,None),'brass':([.30,.20,.105,1],.68,.62,None),'black':([.012,.016,.015,1],.15,.86,None),'hazard':([.59,.35,.075,1],.2,.76,None)})
MATS.clear();MATS.update({k:PBRMaterial(name=k,baseColorFactor=c,metallicFactor=m,roughnessFactor=r,emissiveFactor=e) for k,(c,m,r,e) in PALETTE.items()})

def grime(k):
 rng=np.random.default_rng(184+list(PALETTE).index(k)); n=512
 a=rng.normal(0,1,(n,n)); coarse=gaussian_filter(a,12,mode='wrap'); coarse/=coarse.std(); medium=gaussian_filter(a,2.2,mode='wrap');medium/=medium.std()
 # RGB texture modulates the material's base color, with pitting and streaks.
 val=np.clip(.88+.062*coarse+.035*medium+.027*a, .43,1)
 rgb=np.uint8(np.clip(val[:,:,None]*np.array([255,249,236]),0,255)); im=Image.fromarray(rgb,'RGB');d=ImageDraw.Draw(im)
 for i in range(1250 if k.startswith(('bone','red')) else 480):
  x,y=rng.integers(0,n,2); l=int(rng.integers(1,8)); v=int(rng.integers(82,177));d.line((x,y,x+int(rng.integers(-2,3)),y+l),fill=(v,int(v*.96),int(v*.87)),width=1)
 for i in range(90):
  x,y=rng.integers(0,n,2); l=int(rng.integers(4,28));v=int(rng.integers(100,190));d.line((x,y,x+l,y+int(rng.integers(-4,5))),fill=(v,v,v-5),width=1)
 return im
TEXTURES={k:grime(k) for k in ['bone','bone_light','red','red_light','iron','steel','brass','hazard']}
class Grim(Build):
 def panel(self,n,m,p,outline,back,front):
  # convex polygon in XY, two depths; slight bevelled rim by shrinking front silhouette
  a=np.array(outline,float); c=a.mean(0); inner=c+(a-c)*.91
  pts=np.concatenate([np.column_stack([a,np.full(len(a),back)]),np.column_stack([a,np.full(len(a),front-.025)]),np.column_stack([inner,np.full(len(a),front)])]);self.put(n,m,tm.convex.convex_hull(pts),p)
 def tube(self,n,m,a,b,r,inner,sections=12):
  # open mouth, real interior wall; capped rear
  a=np.array(a,float);b=np.array(b,float);v=b-a;L=np.linalg.norm(v); ang=np.arange(sections)*2*np.pi/sections
  vertices=np.array([[rad*np.cos(x),rad*np.sin(x),z] for rad,z in [(r,-L/2),(r,L/2),(inner,L/2),(inner,-L/2)] for x in ang]);faces=[]
  for ring in range(4):
   for i in range(sections):
    j=(i+1)%sections; x=ring*sections; y=((ring+1)%4)*sections;faces.extend([(x+i,x+j,y+j),(x+i,y+j,y+i)])
  mesh=tm.Trimesh(vertices=vertices,faces=faces,process=False);mesh.fix_normals(); self.put(n,m,mesh,(a+b)/2,tm.geometry.align_vectors([0,0,1],v/L))
 def export(self,path,mode='textured'):
  scene=tm.Scene(base_frame='world');groups=defaultdict(list)
  for n,(parent,M) in self.nodes.items():
   if parent is not None:scene.graph.update(frame_to=n,frame_from=parent,matrix=M)
  for (n,m),parts in self.parts.items():groups[n,'painted' if mode=='mobile' and not m.startswith('glow_') else m].extend((p,m) for p in parts)
  for (n,m),entries in groups.items():
   mesh=tm.util.concatenate([p for p,_ in entries]);v=mesh.vertices[mesh.faces].reshape(-1,3);f=np.arange(len(v)).reshape(-1,3);norm=np.repeat(mesh.face_normals,3,axis=0)
   mesh=tm.Trimesh(vertices=v,faces=f,vertex_normals=norm,process=False)
   if m=='painted':
    mesh.visual=TextureVisuals(material=PBRMaterial(name='painted',baseColorFactor=[1.,1.,1.,1.],metallicFactor=.29,roughnessFactor=.77));mesh.visual.vertex_attributes['color']=np.concatenate([np.tile(MATS[k].baseColorFactor,(len(p.faces)*3,1)) for p,k in entries]).astype(np.uint8)
   else:
    mat=MATS[m];uv=None
    if mode=='textured' and m in TEXTURES:
     c,metal,rough,e=PALETTE[m];mat=PBRMaterial(name=m,baseColorFactor=c,metallicFactor=metal,roughnessFactor=rough,baseColorTexture=TEXTURES[m]);axis=np.argmax(abs(norm),axis=1);uv=np.zeros((len(v),2));
     for ax,(i,j) in enumerate([(2,1),(0,2),(0,1)]):
      mask=axis==ax;uv[mask]=v[mask][:,[i,j]]*1.55+.5
    mesh.visual=TextureVisuals(uv=uv,material=mat)
   g=f'{n}__{m}';scene.add_geometry(mesh,node_name=g,geom_name=g,parent_node_name=n,transform=np.eye(4))
  path=Path(path);path.write_bytes(tm.exchange.gltf.export_glb(scene,include_normals=True));return [sum(len(x.faces) for x in scene.geometry.values()),len(scene.geometry)]

def joint(b,n,p,r,w=.40):
 x,y,z=p;b.cyl(n,'iron',(x-w/2,y,z),(x+w/2,y,z),r,12)
 for s in [-1,1]:
  b.cyl(n,'steel',(x+s*w/2,y,z),(x+s*(w/2+.045),y,z),r*.73,10)
  b.cyl(n,'iron',(x+s*(w/2+.045),y,z),(x+s*(w/2+.065),y,z),r*.43,8)
  b.bolt(n,(x+s*(w/2+.065),y,z),r*.22,(s,0,0),'steel')
def piston(b,n,a,c,r=.045):
 a=np.array(a);c=np.array(c);mid=a+(c-a)*.53;b.cyl(n,'steel',a,c,r,8);b.cyl(n,'iron',a,mid,r*1.6,8);b.cyl(n,'brass',mid-(c-a)*.075,mid+(c-a)*.035,r*1.65,8)
def stripes(b,n,p,count=3,w=.075,h=.105):
 for i in range(count):
  x=(i-(count-1)/2)*w*1.55;b.panel(n,'hazard',(p[0]+x,p[1],p[2]),[(-w/2,-h/2),(w/2,-h/2),(w/2+.07,h/2),(-w/2+.07,h/2)],0,.009)
def body(b):
 root=b.node('mech_root');p=b.node('pelvis',root,(0,1.29,0))
 b.box(p,'iron',(0,0,0),(1.05,.40,.66),.075);b.cyl(p,'steel',(0,.09,0),(0,.28,0),.43,12)
 b.panel(p,'bone',(0,-.035,.34),[(-.26,.15),(.26,.15),(.22,-.13),(.12,-.21),(-.12,-.21),(-.22,-.13)],-.04,.13)
 b.box(p,'iron',(0,.015,.488),(.24,.095,.045),.01)
 t=b.node('torso',p,(0,.25,0))
 # broad main hull and wedge-like sloped glacis
 b.box(t,'iron',(0,.49,-.08),(1.66,1.03,1.03),.15)
 b.wedge(t,'bone',(0,.51,.37),(1.07,.46),(1.60,.67),.91)
 b.panel(t,'bone_light',(0,.49,.57),[(-.61,.31),(.61,.31),(.55,-.19),(.30,-.37),(-.30,-.37),(-.55,-.19)],-.12,.13)
 b.box(t,'iron',(0,.23,.707),(.51,.19,.075),.025)
 for i in range(4):b.box(t,'steel',(0,.16+i*.045,.756),(.40,.018,.016),0)
 # optics recessed under thick brow; no exposed cartoon head
 h=b.node('sensor_head',t,(0,.87,.57));b.box(h,'iron',(0,.01,-.025),(1.03,.33,.29),.045);b.box(h,'black',(0,.018,.13),(.79,.20,.035),.025)
 b.box(h,'bone',(0,.19,.075),(1.08,.13,.35),.035,rot((1,0,0),-.13))
 b.cyl(h,'steel',(-.19,.02,.145),(-.19,.02,.182),.105,12);b.cyl(h,'glow_red',(-.19,.02,.181),(-.19,.02,.193),.066,12)
 for x,y in [( .09,.035),(.24,.035),(.17,-.045)]:
  b.cyl(h,'iron',(x,y,.145),(x,y,.18),.047,8);b.cyl(h,'glow_green',(x,y,.18),(x,y,.19),.026,8)
 for s,side in [(-1,'L'),(1,'R')]:
  b.box(t,'bone',(s*.72,.39,.28),(.37,.65,.70),.09,rot((0,0,1),s*-.16));b.box(t,'red',(s*.76,.70,.28),(.25,.27,.55),.035)
  b.box(t,'iron',(s*.57,.26,.61),(.19,.20,.19),.03);b.lamp(t,(s*.57,.26,.718),'glow_amber',(.09,.065,.022))
  for x,y in [(s*.48,.68),(s*.47,.36),(s*.31,.23)]:b.bolt(t,(x,y,.707),.025,m='iron')
  b.cyl(t,'iron',(s*.68,.65,-.035),(s*.99,.65,-.035),.30,12);b.cyl(t,'steel',(s*.95,.65,-.035),(s*1.03,.65,-.035),.24,12)
  b.node('socket_'+side,t,(s*1.04,.65,-.035))
  # rear radiator, separate exhaust banks and utility rails
  b.box(t,'iron',(s*.44,.52,-.67),(.50,.84,.33),.055);b.box(t,'red',(s*.44,.51,-.855),(.38,.61,.10),.035)
  for i in range(5):b.box(t,'black',(s*.44,.28+i*.105,-.918),(.30,.045,.025),.005)
  b.cyl(t,'steel',(s*.52,.82,-.67),(s*.52,1.09,-.67),.103,10);b.tube(t,'iron',(s*.52,1.04,-.67),(s*.52,1.16,-.67),.12,.078,10)
  b.cyl(t,'iron',(s*.43,1.00,-.17),(s*.43,1.14,-.17),.052,8);b.cyl(t,'steel',(s*.43,1.13,-.17),(s*.43,1.49 if s<0 else 1.38,-.17),.017,6)
  # grab rail
  for z in [-.42,-.08]:b.cyl(t,'steel',(s*.70,1.00,z),(s*.70,1.13,z),.025,6)
  b.cyl(t,'steel',(s*.70,1.13,-.42),(s*.70,1.13,-.08),.025,6)
 stripes(b,t,(0,.44,.702),3,.076,.10)
 b.box(t,'steel',(0,.48,-.65),(.22,.69,.22),.025)
 # shoulder utility mount; same axis as weapon mounts, not a weapon by default
 b.node('socket_top',t,(.49,1.08,-.09))
 for s,side in [(-1,'L'),(1,'R')]:
  hip=b.node('hip_'+side,p,(s*.53,-.065,0));joint(b,hip,(0,0,0),.255,.45)
  b.box(hip,'iron',(s*.045,-.245,.10),(.43,.55,.44),.065,rot((1,0,0),-.24));b.panel(hip,'bone',(s*.04,-.24,.25),[(-.29,.23),(.23,.26),(.30,.13),(.21,-.22),(-.20,-.25),(-.29,-.09)],-.10,.16)
  b.panel(hip,'red',(s*.15,-.16,.412),[(-.10,.13),(.11,.13),(.08,-.13),(-.09,-.15)],-.015,.014)
  for x,y in [(-.19,.12),(.19,.11),(-.13,-.16)]:b.bolt(hip,(s*.04+x,-.24+y,.42),.023,m='iron')
  k=b.node('knee_'+side,hip,(s*.085,-.50,.20));joint(b,k,(0,0,0),.235,.48)
  b.box(k,'iron',(0,-.24,-.075),(.40,.52,.38),.035,rot((1,0,0),.25))
  b.panel(k,'bone',(0,-.31,.09),[(-.25,.23),(.25,.23),(.32,-.11),(.27,-.25),(-.27,-.25),(-.32,-.10)],-.11,.17)
  b.panel(k,'red',(0,-.30,.263),[(-.16,.13),(.16,.13),(.19,-.10),(-.19,-.10)],-.01,.015)
  for x in [-.20,.20]:
   b.bolt(k,(x,-.44,.264),.026,m='iron');piston(b,k,(x,-.035,-.18),(x,-.47,-.31),.040)
  a=b.node('ankle_'+side,k,(0,-.52,-.22));joint(b,a,(0,0,0),.15,.42)
  # thick flat feet, separate toe plates and tread segments
  b.box(a,'rubber',(0,-.155,.17),(.67,.10,.90),.025)
  b.wedge(a,'iron',(0,-.065,.15),(.68,.88),(.54,.57),.24)
  for x in [-.16,.16]:b.box(a,'bone',(x,-.065,.43),(.29,.20,.36),.055,rot((1,0,0),.17))
  for z in [-.16,.07,.32,.54]:
   for x in [-.29,.29]:b.box(a,'steel',(x,-.145,z),(.13,.10,.12),.012)
 return root
def arm(b,kind,parent='world',prefix='arm',side=1):
 a=b.node(prefix,parent);joint(b,a,(0,0,0),.255,.42)
 b.box(a,'iron',(0,-.20,-.015),(.45,.57,.48),.06)
 b.panel(a,'bone',(0,.01,.18),[(-.33,.20),(.28,.20),(.36,.06),(.27,-.25),(-.26,-.25),(-.34,-.12)],-.38,.20)
 b.panel(a,'red',(0,-.025,.382),[(-.23,.15),(.23,.15),(.24,-.12),(-.22,-.19)],-.025,.025)
 # Stencil 03 on the shoulder: flat paint-like bars, not raised armor.
 for digit,xx in [('0',-.075),('3',.075)]:
  for seg,(dx,dy,ww,hh) in enumerate([(0,.064,.078,.014),(0,0,.078,.014),(0,-.064,.078,.014),(-.044,.032,.014,.060),(-.044,-.032,.014,.060),(.044,.032,.014,.060),(.044,-.032,.014,.060)]):
   if seg in ({0,2,3,4,5,6} if digit=='0' else {0,1,2,5,6}):b.box(a,'bone_light',(xx+dx,-.025+dy,.409),(ww,hh,.004),0)
 for x,y in [(-.23,.12),(.22,.12),(-.19,-.17),(.18,-.14)]:b.bolt(a,(x,y,.414),.022,m='iron')
 # layered outer armor and visible elbow ram
 for s in [-1,1]:
  b.box(a,'bone',(s*.28,-.035,-.05),(.14,.40,.52),.045,rot((0,0,1),s*.12));piston(b,a,(s*.19,-.13,-.23),(s*.19,-.47,-.19),.035)
 e=b.node(prefix+'_elbow',a,(0,-.49,.035));joint(b,e,(0,0,0),.185,.39)
 if kind=='power_fist':
  b.box(e,'iron',(0,-.21,.045),(.45,.46,.43),.055);b.panel(e,'bone',(0,-.22,.21),[(-.26,.19),(.26,.19),(.24,-.20),(-.24,-.20)],-.10,.15)
  b.box(e,'red',(0,-.23,.38),(.31,.24,.045),.025);stripes(b,e,(0,-.24,.405),2,.065,.12)
  w=b.node(prefix+'_wrist',e,(0,-.43,.075));b.box(w,'iron',(0,-.075,.06),(.51,.25,.39),.045)
  for i in range(4):
   x=(i-1.5)*.127;b.box(w,'steel',(x,-.22,.15),(.115,.22,.26),.021);b.box(w,'iron',(x,-.25,.26),(.108,.12,.08),.012);b.box(w,'steel',(x,-.24,.31),(.085,.095,.035),.008)
  b.box(w,'iron',(-side*.29,-.11,.14),(.15,.25,.20),.03,rot((0,0,1),side*.32));b.node(prefix+'_strike',w,(0,-.33,.30))
 elif kind=='gatling':
  b.box(e,'iron',(0,-.13,.21),(.49,.45,.67),.065);b.box(e,'bone',(0,.04,.19),(.53,.19,.61),.045);b.box(e,'red',(0,-.15,.49),(.48,.33,.15),.025)
  for s in [-1,1]:
   b.box(e,'steel',(s*.25,-.12,.13),(.08,.25,.40),.022)
   for i in range(3):b.box(e,'black',(s*.297,-.12,-.02+i*.12),(.018,.14,.055),.005)
  b.lamp(e,(0,.12,.43),'glow_red',(.075,.035,.02));b.cyl(e,'steel',(0,-.15,.51),(0,-.15,.66),.245,12)
  r=b.node(prefix+'_barrel_spin',e,(0,-.15,.64));b.cyl(r,'iron',(0,0,0),(0,0,.91),.07,8)
  for i in range(6):
   ang=i*np.pi/3;x=.145*np.cos(ang);y=.145*np.sin(ang);b.cyl(r,'steel',(x,y,.01),(x,y,.83),.056,8);b.tube(r,'iron',(x,y,.77),(x,y,.95),.072,.042,8)
  for z in [.10,.54,.76]:b.cyl(r,'iron',(0,0,z),(0,0,z+.065),.214,12)
  b.node(prefix+'_muzzle',e,(0,-.15,1.59))
 elif kind=='rocket_launcher':
  b.box(e,'iron',(0,-.13,.22),(.59,.59,.66),.065);b.box(e,'bone',(0,-.13,.24),(.67,.64,.63),.055);b.box(e,'red',(0,-.13,.565),(.61,.58,.11),.025)
  for i,(x,y) in enumerate([(-.145,-.275),(.145,-.275),(-.145,.015),(.145,.015)]):
   b.cyl(e,'black',(x,y,.618),(x,y,.625),.103,12);b.tube(e,'steel',(x,y,.61),(x,y,.75),.121,.086,12);b.node(prefix+'_muzzle_'+str(i),e,(x,y,.75))
  b.lamp(e,(0,.215,.48),'glow_red',(.085,.035,.02))
 elif kind=='flamethrower':
  b.box(e,'iron',(0,-.12,.19),(.42,.41,.53),.04);b.box(e,'bone',(0,.035,.16),(.49,.18,.49),.04)
  for x in [-.235,.235]:
   b.cyl(e,'red',(x,-.21,-.15),(x,-.21,.37),.13,12);b.cyl(e,'steel',(x,-.21,.32),(x,-.21,.40),.13,12);b.cyl(e,'iron',(x,-.21,-.16),(x,-.21,-.085),.138,12);b.cyl(e,'iron',(x,-.21,.09),(x,-.21,.14),.137,12)
  b.cyl(e,'steel',(0,-.13,.36),(0,-.13,.87),.10,10);b.tube(e,'iron',(0,-.13,.70),(0,-.13,1.02),.15,.092,12)
  b.cyl(e,'brass',(0,-.265,.76),(0,-.265,.96),.035,8);b.cyl(e,'glow_amber',(0,-.265,.95),(0,-.265,.975),.021,8);b.lamp(e,(0,.125,.43),'glow_green',(.07,.035,.02));b.node(prefix+'_muzzle',e,(0,-.13,1.02))
 else:raise ValueError(kind)
 return a

def top_pod(b,parent='world',prefix='top_pod'):
 n=b.node(prefix,parent);b.box(n,'iron',(0,.06,0),(.40,.15,.34),.025)
 b.box(n,'red',(0,.29,.035),(.53,.43,.61),.05);b.box(n,'bone',(0,.29,.34),(.53,.43,.12),.04)
 for i,(x,y) in enumerate([(-.115,.18),(.115,.18),(-.115,.39),(.115,.39)]):
  b.cyl(n,'black',(x,y,.40),(x,y,.405),.080,10);b.tube(n,'iron',(x,y,.395),(x,y,.48),.10,.073,10);b.node(prefix+'_muzzle_'+str(i),n,(x,y,.48))
 return n

if __name__=='__main__':
 import json
 stats={}
 for mode in ['textured','mobile']:
  folder=OUT if mode=='textured' else OUT/'mobile';folder.mkdir(exist_ok=True)
  assets={};b=Grim();body(b);assets['mech_body']=b
  for k in ['power_fist','gatling','rocket_launcher','flamethrower']:
   b=Grim();arm(b,k,side=-1);assets['arm_'+k]=b
  b=Grim();body(b);arm(b,'power_fist','socket_L','arm_L',-1);arm(b,'gatling','socket_R','arm_R');assets['mech_assembled']=b
  b=Grim();top_pod(b);assets['top_rocket_pod']=b
  b=Grim();body(b);arm(b,'power_fist','socket_L','arm_L',-1);arm(b,'gatling','socket_R','arm_R');top_pod(b,'socket_top');assets['mech_heavy']=b
  stats[mode]={k:b.export(folder/(k+'.glb'),mode) for k,b in assets.items()}
 print(json.dumps(stats,indent=2));(OUT/'stats.json').write_text(json.dumps(stats,indent=2))
