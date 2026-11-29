"""Original fictional, nonfunctional low-poly game prop. Y up, +Z forward."""
import json, struct
from pathlib import Path
import numpy as np
import trimesh
from trimesh.transformations import translation_matrix

OUT=Path(__file__).resolve().parent
S=trimesh.Scene(base_frame='world')
S.graph.update(frame_to='root',frame_from='world',matrix=np.eye(4))
parts={}
C={ 'olive': '#545b42', 'light_olive':'#747b57', 'dark':'#292e30', 'black':'#181b1c', 'steel':'#858b89', 'edge':'#b0b0a3', 'orange':'#bc642d', 'gold':'#e8ad4d', 'rubber':'#353535', 'red':'#783e31' }
def rgb(c):
    c=C.get(c,c).lstrip('#'); return [int(c[i:i+2],16) for i in (0,2,4)]+[255]
def add(label,m,c):
    m.unmerge_vertices(); m.visual.vertex_colors=np.tile(rgb(c),(len(m.vertices),1)); parts.setdefault(label,[]).append(m)
def box(label,center,extent,c):
    m=trimesh.creation.box(extents=extent); m.apply_translation(center); add(label,m,c)
def rod(label,a,b,r,c,n=10,r2=None):
    a,b=np.array(a),np.array(b); d=b-a; h=np.linalg.norm(d)
    # axisymmetric tapered or cylindrical decorative solid
    m=trimesh.creation.cylinder(radius=r,height=h,sections=n) if r2 is None else loft([( -h/2,r), (h/2,r2)],n)
    m.apply_transform(trimesh.geometry.align_vectors([0,0,1],d/h)); m.apply_translation((a+b)/2); add(label,m,c)
def loft(rings,n=8):
    ang=np.arange(n)*2*np.pi/n+np.pi/n
    vertices=np.array([[r*np.cos(t),r*np.sin(t),z] for z,r in rings for t in ang])
    faces=[]
    for j in range(len(rings)-1):
        for i in range(n):
            a=j*n+i;b=j*n+(i+1)%n;c=b+n;d=a+n;faces += [(a,b,c),(a,c,d)]
    faces += [(0,i+1,i) for i in range(1,n-1)]
    off=(len(rings)-1)*n;faces += [(off,off+i,off+i+1) for i in range(1,n-1)]
    return trimesh.Trimesh(vertices=vertices,faces=faces,process=False)
def shell(label,center,rings,c):
    # bevelled rectangular silhouette, longitudinal axis +Z
    verts=[]; faces=[]
    for z,w,h in rings:
        k=min(w,h)*.19; w/=2;h/=2
        verts += [[x,y,z] for x,y in [(-w+k,-h),(w-k,-h),(w,-h+k),(w,h-k),(w-k,h),(-w+k,h),(-w,h-k),(-w,-h+k)]]
    for j in range(len(rings)-1):
        for i in range(8):
            a=j*8+i;b=j*8+(i+1)%8;faces += [(a,b,b+8),(a,b+8,a+8)]
    faces += [(0,i+1,i) for i in range(1,7)]; off=(len(rings)-1)*8; faces += [(off,off+i,off+i+1) for i in range(1,7)]
    m=trimesh.Trimesh(vertices=verts,faces=faces,process=False);m.apply_translation(center);add(label,m,c)
# Broad armored receiver and front assembly. All forms are aesthetic solids.
shell('receiver',(0,.084,.12),[(-.115,.075,.074),(-.085,.116,.105),(.112,.116,.105),(.157,.083,.075)],'olive')
shell('upper_shroud',(0,.128,.13),[(-.093,.078,.026),(-.07,.092,.038),(.125,.092,.038),(.145,.068,.025)],'dark')
for sign in [-1,1]:
    box('side_armor', (sign*.058,.092,.093),(.008,.048,.141),'light_olive')
    for z in [.043,.072,.101,.130]: box('side_vents',(sign*.063,.092,z),(.004,.023,.010),'black')
    for z in [.035,.22]:
        rod('decorative_fasteners',(sign*.057,.103,z),(sign*.066,.103,z),.009,'steel',6)
# angular rear brace
shell('rear_brace',(0,.071,-.105),[(-.105,.073,.087),(-.085,.073,.087),(-.025,.044,.051),(.02,.053,.059)],'dark')
box('rear_pad',(0,.071,-.215),(.081,.092,.017),'rubber')
shell('rear_link',(0,.071,-.055),[(-.046,.045,.047),(.040,.045,.047),(.085,.070,.075)],'dark')
# Grip is centered on root at the intended right hand anchor.
rod('grip_R',(0,-.053,-.016),(0,.038,.013),.024,'black',8)
for t in [.15,.32,.49,.66,.83]:
    a=np.array([0,-.053,-.016]); b=np.array([0,.038,.013]); p=a+(b-a)*t; d=(b-a)/np.linalg.norm(b-a)*.0035
    rod('grip_R_ribs',p-d,p+d,.026,'rubber',8)
# purely decorative trigger guard silhouette
for a,b in [((0,.030,.029),(0,.027,.073)),((0,.027,.073),(0,-.026,.064)),((0,-.026,.064),(0,-.040,.007))]: rod('grip_guard',a,b,.006,'dark',6)
# paired stylized energy cells slung under body
for x,s in [(-.043,'R'),(.043,'L')]:
    label='canister_'+s
    rod(label,(x,-.027,.089),(x,-.027,.258),.032,'orange',10)
    for z in [.096,.241]: rod(label,(x,-.027,z-.010),(x,-.027,z+.010),.035,'dark',10)
    rod(label,(x,-.027,.258),(x,-.027,.268),.023,'steel',8)
    box('canister_markings',(x,-.060,.164),(.030,.003,.045),'gold')
# fore-end and second grip
shell('fore_end',(0,.081,.314),[(-.082,.075,.069),(-.06,.087,.080),(.037,.073,.068),(.065,.054,.052)],'dark')
for z in [.264,.286,.308,.330]: shell('fore_ribs',(0,.081,z),[(-.005,.089,.083),(.005,.089,.083)],'olive')
rod('grip_L',(0,-.035,.318),(0,.044,.308),.022,'black',8)
for y in [-.024,-.009,.006,.021]: rod('grip_L_ribs',(0,y-.003,.314),(0,y+.003,.314),.024,'rubber',8)
# thick nozzle with stepped angular heat-shield silhouette and closed ember face
rod('nozzle_stem',(0,.082,.368),(0,.082,.451),.026,'steel',10)
rod('nozzle',(0,.082,.422),(0,.082,.486),.034,'dark',10,r2=.043)
rod('nozzle_rim',(0,.082,.475),(0,.082,.496),.045,'black',10)
rod('nozzle_face',(0,.082,.496),(0,.082,.498),.030,'red',10)
rod('nozzle_glow',(0,.082,.498),(0,.082,.499),.016,'gold',8)
for i in range(8):
    a=2*np.pi*i/8; x,y=np.cos(a)*.035,.082+np.sin(a)*.035
    rod('nozzle_shield_ribs',(x*.78,.082+(y-.082)*.78,.434),(x,y,.476),.005,'steel',6)
# distinctive caution stripes and status lamp
for i in range(3):
    box('warning_stripes',(0,.148,.117+i*.017),(.051,.004,.008),'gold')
box('status_light',(0,.148,.067),(.020,.005,.014),'red')
# Export independent named parts in root frame, with socket nodes.
for name, meshes in parts.items():
    m=trimesh.util.concatenate(meshes)
    S.add_geometry(m,node_name=name,geom_name=name,parent_node_name='root',transform=np.eye(4))
sockets={'socket_grip_R':[0,0,0], 'socket_grip_L':[0,0,.314], 'socket_muzzle':[0,.082,.501], 'socket_nozzle':[0,.082,.501], 'socket_shoulder':[0,.071,-.224]}
for name,pos in sockets.items(): S.graph.update(frame_to=name,frame_from='root',matrix=translation_matrix(pos))
(OUT/'flamethrower.glb').write_bytes(S.export(file_type='glb'))
triangles=sum(len(m.faces) for m in S.geometry.values())
rig={'asset':'flamethrower.glb','coordinate_system':{'up':'+Y','forward':'+Z','character_left':'+X','scale':'one-unit-tall survivor'},'root':'root','sockets':{name:{'translation':pos,'parent':'root'} for name,pos in sockets.items()},'groups':{'body':[name for name in parts if not name.startswith('canister_')],'reload':['canister_R','canister_L','canister_markings'],'socket':list(sockets)},'triangles':triangles,'note':'Original fictional nonfunctional visual mesh; no real-world construction detail.'}
(OUT/'flamethrower_rig.json').write_text(json.dumps(rig,indent=2)+'\n')
# Confirm exact exported glTF node names, attributes and face count.
b=(OUT/'flamethrower.glb').read_bytes(); size,typ=struct.unpack_from('<II',b,12); doc=json.loads(b[20:20+size]); names={n.get('name') for n in doc['nodes']}; assert {'root',*sockets,*parts}<=names
assert all('COLOR_0' in p['attributes'] for m in doc['meshes'] for p in m['primitives'])
print('triangles',triangles,'nodes',len(names),'bytes',len(b),'bounds',S.bounds)
# Render the actual mesh, not a concept illustration. Orthographic painter renderer.
import matplotlib; matplotlib.use('Agg')
import matplotlib.pyplot as plt
from matplotlib.collections import PolyCollection
from matplotlib.colors import to_rgb
fig,ax=plt.subplots(figsize=(11,5.2),dpi=150)
fig.patch.set_facecolor('#15191d');ax.set_facecolor('#15191d')
# Camera from character right, slightly above, looking toward rear; horizontal screen is +Z.
cam=np.array([-1.,.52,.52]);cam/=np.linalg.norm(cam)
right=np.cross([0,1,0],cam);right/=np.linalg.norm(right); up=np.cross(cam,right)
# reverse projected horizontal so front goes right
right=right
light=np.array([-.6,1,.45]);light/=np.linalg.norm(light)
polys=[]; colors=[]; depths=[]; vertex_depths=[]
for m in S.geometry.values():
    for f,n in zip(m.faces,m.face_normals):
        v=m.vertices[f]; p=np.column_stack((v@right,v@up)); base=m.visual.vertex_colors[f[0],:3]/255
        shade=.56+.44*max(0,np.dot(n,light)); polys.append(p);colors.append(np.clip(base*shade,0,1));depths.append(np.mean(v@cam));vertex_depths.append(v@cam)
# Depth-buffered rasterization avoids painter sorting artifacts on intersecting parts.
allp=np.concatenate(polys); lo=allp.min(axis=0)-.012; hi=allp.max(axis=0)+.012
scale=2200; w,h=np.ceil((hi-lo)*scale).astype(int)+1
buf=np.zeros((h,w,3),dtype=np.uint8); buf[:]=[21,25,29]; zbuf=np.full((h,w),-np.inf)
for p,col,d in zip(polys,colors,vertex_depths):
    q=(p-lo)*scale; x0,y0=np.maximum(0,np.floor(q.min(axis=0)).astype(int)); x1,y1=np.minimum([w-1,h-1],np.ceil(q.max(axis=0)).astype(int));
    if x0>x1 or y0>y1: continue
    xx,yy=np.meshgrid(np.arange(x0,x1+1)+.5,np.arange(y0,y1+1)+.5)
    a,b,c=q; den=(b[1]-c[1])*(a[0]-c[0])+(c[0]-b[0])*(a[1]-c[1]);
    if abs(den)<1e-8: continue
    u=((b[1]-c[1])*(xx-c[0])+(c[0]-b[0])*(yy-c[1]))/den; v=((c[1]-a[1])*(xx-c[0])+(a[0]-c[0])*(yy-c[1]))/den; t=1-u-v
    zz=u*d[0]+v*d[1]+t*d[2]; sub=zbuf[y0:y1+1,x0:x1+1]; mask=(u>=-1e-7)&(v>=-1e-7)&(t>=-1e-7)&(zz>sub); sub[mask]=zz[mask]; buf[y0:y1+1,x0:x1+1][mask]=(col*255).astype(np.uint8)
ax.imshow(buf,origin='lower',extent=[lo[0],hi[0],lo[1],hi[1]],interpolation='antialiased');ax.set_xlim(lo[0]-.05,hi[0]+.05);ax.set_ylim(lo[1]-.07,hi[1]+.07);ax.set_aspect('equal');ax.axis('off')
fig.text(.055,.92,'FLAMETHROWER  /  FIELD SALVAGE',color='#e8e6df',fontsize=14,weight='bold',family='monospace');fig.text(.055,.06,f'ZOMBIEBOX  •  {triangles:,} TRIANGLES  •  ACTUAL MESH RENDER',color='#a0a6a8',fontsize=9,family='monospace')
for name,label,offset in [('socket_grip_R','RIGHT GRIP',(-.025,-.10)),('socket_grip_L','SUPPORT GRIP',(.025,-.09)),('socket_nozzle','NOZZLE',(.005,.083))]:
    p=np.array(sockets[name]);q=(p@right,p@up);ax.annotate(label,xy=q,xytext=(q[0]+offset[0],q[1]+offset[1]),color='#e0ba78',fontsize=8,family='monospace',ha='center',arrowprops={'arrowstyle':'-','color':'#e0ba78','lw':.8},annotation_clip=False)
fig.savefig(OUT/'flamethrower_preview.png',facecolor=fig.get_facecolor(),bbox_inches='tight',pad_inches=.25);plt.close(fig)
