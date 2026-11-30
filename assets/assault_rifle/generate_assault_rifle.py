"""Original fictional game prop. Coordinates are arbitrary survivor-relative units.
Requires numpy, trimesh, matplotlib. No real weapon dimensions or functional internals.
"""
from pathlib import Path
import json, numpy as np, trimesh
from trimesh.transformations import translation_matrix
OUT = Path(__file__).resolve().parent
P = dict(steel='#333b40', black='#202529', edge='#535d60', olive='#59604a', olive_light='#747a5e', grip='#2a3030', dark='#161b1d', accent='#a38a57', sight='#849b93')
def rgba(c):
    s=P.get(c,c).lstrip('#'); return np.array([int(s[i:i+2],16) for i in (0,2,4)]+[255],dtype=np.uint8)
parts={}; nodes={}
def group(name, pivot=(0,0,0), parent='root', role='body'):
    nodes[name]={'parent':parent,'translation':list(pivot),'role':role}; parts[name]=[]
def put(name,m,c):
    m.visual.vertex_colors=np.tile(rgba(c),(len(m.vertices),1)); parts[name].append(m)
def chamfer(name,center,size,c,b=.008):
    h=np.array(size)/2; b=min(b,*h*.45); pts=[]
    for i in range(3):
        for a in [-1,1]:
            for d in [-1,1]:
                for e in [-1,1]:
                    p=h*np.array([a,d,e]); p[i]-=np.sign(p[i])*b; pts.append(p+center)
    put(name,trimesh.convex.convex_hull(pts),c)
def box(name,center,size,c):
    m=trimesh.creation.box(extents=size); m.apply_translation(center); put(name,m,c)
def profile(name, points, width,c,x=0):
    # Convex silhouette segment, extruded across X.
    verts=[[x+s*width/2,y,z] for s in [-1,1] for z,y in points]
    put(name,trimesh.convex.convex_hull(verts),c)
def tube(name,center,r,length,c,sections=8):
    m=trimesh.creation.cylinder(radius=r,height=length,sections=sections); m.apply_translation(center); put(name,m,c)
def socket(name,pivot,parent='root'):
    nodes[name]={'parent':parent,'translation':list(pivot),'role':'socket'}
# Root is the right-hand grip, +Z is forward, +Y up.
group('receiver'); chamfer('receiver',(0,.094,.055),(.085,.110,.31),'steel',.008)
chamfer('receiver',(0,.151,.060),(.077,.032,.306),'edge',.006)
chamfer('receiver',(0,.045,.035),(.078,.036,.22),'black',.006)
for s in [-1,1]:
    box('receiver',(s*.043,.102,.041),(.003,.031,.172),'black')
    box('receiver',(s*.045,.113,-.027),(.004,.006,.060),'edge')
    box('receiver',(s*.045,.079,-.063),(.004,.014,.022),'accent')
group('handguard'); chamfer('handguard',(0,.101,.285),(.088,.102,.208),'olive',.012)
chamfer('handguard',(0,.149,.283),(.076,.023,.204),'steel',.004)
chamfer('handguard',(0,.054,.283),(.070,.020,.194),'black',.004)
for s in [-1,1]:
    for z in [.212,.248,.284,.320,.356]:
        box('handguard',(s*.044,.108,z),(.004,.017,.021),'dark')
    box('handguard',(s*.045,.075,.282),(.004,.009,.174),'olive_light')
group('stock'); chamfer('stock',(0,.111,-.126),(.060,.050,.080),'steel',.005); profile('stock',[(-.124,.134),(-.326,.132),(-.355,.109),(-.355,.006),(-.323,.006),(-.238,.069),(-.124,.085)],.067,'olive')
profile('stock',[(-.12,.135),(-.315,.145),(-.337,.132),(-.325,.108),(-.125,.109)],.072,'black')
chamfer('stock',(0,.067,-.354),(.075,.133,.026),'grip',.006)
profile('stock',[(-.319,.087),(-.319,.041),(-.242,.087)],.071,'dark')
group('pistol_grip'); profile('pistol_grip',[(-.080,.057),(-.022,.053),(-.012,.012),(-.049,-.080),(-.103,-.080),(-.112,-.060)],.051,'grip')
for s in [-1,1]:
    for i in range(4):
        box('pistol_grip',(s*.026,-.012-i*.015,-.064-i*.004),(.003,.005,.034),'edge')
group('trigger_guard'); box('trigger_guard',(0,.018,.023),(.040,.010,.079),'black'); box('trigger_guard',(0,.037,.060),(.040,.047,.010),'black')
# Solid cosmetic details only; the asset has no internal or operational geometry.
group('magazine',(0,.038,.117),role='reload'); profile('magazine',[(-.037,0),(.037,0),(.039,-.068),(.066,-.145),(.052,-.164),(-.020,-.158),(-.045,-.075)],.060,'black')
profile('magazine',[(-.036,-.026),(.032,-.026),(.033,-.065),(.053,-.133),(-.015,-.135),(-.037,-.067)],.062,'steel')
for s in [-1,1]:
    for i in range(3): box('magazine',(s*.032,-.080-i*.019,.003+i*.005),(.003,.006,.051),'edge')
chamfer('magazine',(0,-.157,.020),(.066,.016,.083),'grip',.004)
group('action',(0,.113,.022),role='action'); chamfer('action',(-.046,0,.045),(.010,.029,.104),'dark',.002); box('action',(-.052,.002,.003),(.013,.012,.026),'edge')
group('barrel_shroud'); tube('barrel_shroud',(0,.105,.412),.023,.086,'steel'); tube('barrel_shroud',(0,.105,.465),.027,.052,'black'); tube('barrel_shroud',(0,.105,.493),.029,.017,'edge')
# Dark flat end surface gives a stylized muzzle silhouette without functional internals.
tube('barrel_shroud',(0,.105,.502),.016,.002,'dark')
group('top_rail'); box('top_rail',(0,.173,.095),(.046,.012,.283),'black'); box('top_rail',(0,.173,.283),(.046,.012,.171),'black')
for z in np.arange(-.035,.36,.035): box('top_rail',(0,.181,float(z)),(.056,.007,.012),'edge')
group('optic'); chamfer('optic',(0,.193,.059),(.048,.021,.080),'black',.003); chamfer('optic',(0,.228,.059),(.064,.052,.069),'steel',.008)
box('optic',(0,.228,.095),(.035,.027,.003),'sight'); box('optic',(0,.228,.023),(.035,.027,.003),'dark')
group('front_sight'); chamfer('front_sight',(0,.187,.363),(.033,.019,.027),'black',.003)
socket('socket_grip_R',(0,0,0)); socket('socket_grip_L',(0,.045,.283)); socket('socket_muzzle',(0,.105,.504)); socket('socket_shoulder',(0,.069,-.368)); socket('socket_eject',(-.049,.113,.064)); socket('socket_optic',(0,.181,.059)); socket('socket_sling',(.043,.122,-.094))
# Recenter the asset on the middle of the right-hand grip.
for name,n in nodes.items():
    if name != 'socket_grip_R': n['translation']=(np.array(n['translation'])+[0,.015,.060]).round(6).tolist()
scene=trimesh.Scene(base_frame='root'); data={}; meshes=[]
for name,n in nodes.items():
    transform=translation_matrix(n['translation'])
    if name in parts:
        m=trimesh.util.concatenate(parts[name]); m.unmerge_vertices(); m.visual.vertex_colors=m.visual.vertex_colors.copy()
        scene.add_geometry(m, node_name=name,geom_name=name,parent_node_name=n['parent'],transform=transform)
        data[name]={'positions':np.round(m.vertices,6).tolist(),'normals':np.round(m.vertex_normals,6).tolist(),'colors_rgba8':m.visual.vertex_colors.tolist(),'indices':m.faces.flatten().tolist()}
        world=m.copy(); world.apply_translation(n['translation']); meshes.append(world)
    else: scene.graph.update(frame_to=name,frame_from=n['parent'],matrix=transform)
(OUT/'assault_rifle.glb').write_bytes(scene.export(file_type='glb'))
tri=sum(len(m.faces) for m in meshes)
rig={'name':'assault_rifle','coordinate_system':{'up':'+Y','forward':'+Z','character_left':'+X','units':'survivor-relative','origin':'right hand grip'},'root':'root','triangle_count':tri,'nodes':nodes}
(OUT/'assault_rifle_rig.json').write_text(json.dumps(rig,indent=2)+'\n')
(OUT/'assault_rifle_mesh.json').write_text(json.dumps({'rig':rig,'meshes':data},separators=(',',':'))+'\n')
# Actual geometry preview with two orthographic views, painter sorted with directional light.
import matplotlib; matplotlib.use('Agg')
import matplotlib.pyplot as plt
from matplotlib.collections import PolyCollection
mesh=trimesh.util.concatenate(meshes)
fig=plt.figure(figsize=(12,7),facecolor='#14191d')
fig.text(.065,.91,'ASSAULT RIFLE',color='#e6e7e2',fontsize=26,weight='bold')
fig.text(.067,.865,'ZOMBIEBOX   /   ORIGINAL LOW-POLY GAME PROP',color='#a7b1ae',fontsize=10)
def render(ax, view, label):
    view=np.array(view,dtype=float); view/=np.linalg.norm(view)
    u=np.cross([0,1,0],view); u/=np.linalg.norm(u); v=np.cross(view,u)
    if u[2]<0: u=-u; v=np.cross(u,view)
    pts=mesh.vertices; xy=np.column_stack([pts@u,pts@v]); depth=(pts@view)[mesh.faces].mean(axis=1); order=np.argsort(depth)
    colors=mesh.visual.vertex_colors[mesh.faces[:,0],:3]/255
    light=np.array([-.5,.8,.5]); light/=np.linalg.norm(light)
    shade=.78+.45*np.maximum(0,mesh.face_normals@light)
    colors=np.clip(colors*shade[:,None]*1.65,0,1)
    # Z-buffered rasterization avoids painter-sort artifacts where surfaces overlap.
    w,h=1300,500
    lo=xy.min(axis=0); hi=xy.max(axis=0); scale=min((w-90)/(hi[0]-lo[0]),(h-70)/(hi[1]-lo[1])); pixel=(xy-(lo+hi)/2)*scale+[w/2,h/2]
    pix=np.zeros((h,w,3),dtype=float); pix[:]=[20/255,25/255,29/255]; zbuf=np.full((h,w),-np.inf); zs=pts@view
    for j,f in enumerate(mesh.faces):
        a,b,c=pixel[f]; x0,y0=np.maximum(np.floor(np.min([a,b,c],axis=0)).astype(int),0); x1,y1=np.minimum(np.ceil(np.max([a,b,c],axis=0)).astype(int),[w-1,h-1]);
        if x1<x0 or y1<y0: continue
        det=(b[1]-c[1])*(a[0]-c[0])+(c[0]-b[0])*(a[1]-c[1]);
        if abs(det)<1e-9: continue
        X,Y=np.meshgrid(np.arange(x0,x1+1)+.5,np.arange(y0,y1+1)+.5)
        aa=((b[1]-c[1])*(X-c[0])+(c[0]-b[0])*(Y-c[1]))/det; bb=((c[1]-a[1])*(X-c[0])+(a[0]-c[0])*(Y-c[1]))/det; cc=1-aa-bb
        zz=aa*zs[f[0]]+bb*zs[f[1]]+cc*zs[f[2]]; tile=zbuf[y0:y1+1,x0:x1+1]; mask=(aa>=-1e-6)&(bb>=-1e-6)&(cc>=-1e-6)&(zz>tile)
        tile[mask]=zz[mask]; pix[y0:y1+1,x0:x1+1][mask]=colors[j]
    ax.imshow(pix,origin='lower'); ax.axis('off'); ax.text(.01,.015,label,transform=ax.transAxes,color='#a7b1ae',fontsize=9)

render(fig.add_axes([.07,.49,.86,.34]),[-1,.29,.30],'01  /  THREE-QUARTER')
render(fig.add_axes([.07,.09,.86,.34]),[1,0,0],'02  /  SIDE PROFILE')
fig.text(.067,.045,f'{tri:,} TRIANGLES     •     VERTEX COLORS     •     RIGID PARTS',color='#a7b1ae',fontsize=9)
fig.savefig(OUT/'assault_rifle_preview.png',dpi=150,facecolor=fig.get_facecolor()); plt.close(fig)
print('triangles:',tri,'mesh groups:',len(parts),'sockets:',len(nodes)-len(parts),'bounds:',mesh.bounds)
