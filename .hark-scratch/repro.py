import ezdxf, sys, os
doc = ezdxf.new("R2018")
doc.header["$INSUNITS"] = 4
msp = doc.modelspace()
msp.add_line((10000, 20000), (30000, 20000))
msp.add_circle((13000, 22000), 1000)
msp.add_text("MODEL-ONLY", height=500, dxfattribs={"insert": (12000, 16500)})
msp.add_text("OUTSIDE", height=500, dxfattribs={"insert": (100000, 100000)})
doc.layers.add("HIDDEN")
lay = doc.layouts.get("Layout1")
for vp in list(lay.query("VIEWPORT")):
    lay.delete_entity(vp)
clip = lay.add_circle((420, 300), 180)
for i,(x,label) in enumerate([(0.,"SHEET-A"),(1000.,"SHEET-B")]):
    lay.add_lwpolyline([(x,0),(x+841,0),(x+841,594),(x,594)], close=True)
    vp = lay.add_viewport(center=(x+420,300), size=(600,400), view_center_point=(20000,20000), view_height=40000)
    if i == 0:
        vp.dxf.clipping_boundary_handle = clip.dxf.handle
        vp.dxf.flags = vp.dxf.flags | 0x10000
        vp.frozen_layers = ["HIDDEN"]
    for y,v in [(20,"1:100"),(45,label),(70,"PLAN")]:
        lay.add_text(v, height=10, dxfattribs={"insert": (x+620,y)})
doc.saveas(sys.argv[1])

