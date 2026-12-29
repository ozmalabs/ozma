import pytest
from controller.media_router import MediaItem,MediaRouter,MediaRouterConfig
from controller.picture_policy import plan,ORDER,DEPENDENCIES
from controller.picture_session import PictureSession
from controller.picture_display import composite,display_output

CTX={'device':'lab','source':'HDMI1','mode':'Cinema','dynamic_range':'sdr','firmware':'fixture'}
TV={'context':CTX,'tone_mapped':False,'qualification':{'context':CTX.copy(),
    'verified_values':{'backlight':[20,50],'overscan':[False]},
    'profiles':{'night':{'backlight':20,'overscan':0,'sharpness':100,'factory_gain':999}}}}


def test_dependencies_and_scope():
    for step,deps in DEPENDENCIES.items():
        assert all(ORDER.index(d)<ORDER.index(step) for d in deps)
    def run(tv):return plan({'Type':'Movie','VideoRangeType':'SDR'},tv,preference='adaptive',lux=4)
    assert run(TV)['settings']=={'backlight':20}
    for field in CTX:
        assert not run({**TV,'context':{**CTX,field:'different'}})['settings']
    assert not run({'factory_configuration_only':True})['settings']
    assert plan({'Type':'Movie','Genres':['Animation']},preference='adaptive')['intent']=='animation'
    assert plan({'Type':'Movie','Genres':['Sport']},preference='adaptive')['intent']=='sport'
    assert plan({'kind':'desktop'},preference='night')['intent']=='desktop'


@pytest.mark.parametrize('dr',['hdr10','hdr10plus','dolby_vision','hlg','unknown'])
def test_preserve_hdr_and_unknown(dr):
    result=plan({'kind':'movie','dynamic_range':dr},dict(TV,owns_pixels=True,sdr_gain=True),preference='night')
    assert not result['settings'] and not result['timeline']
    assert result['output']['effect']=='passthrough'


def test_scene_timeline():
    scenes=[dict(start_s=i,end_s=i+2,luma=v) for i,v in [(0,0.1),(2,0.1),(6,0.95)]]
    def run(pref,processed):
        return plan({'kind':'movie'},dict(TV,owns_pixels=True,sdr_gain=True,tone_mapped=processed),
                    analysis={'dynamic_range':'sdr','scenes':scenes},preference=pref)
    assert run('night',False)['timeline']==[dict(start_s=0,end_s=4,gain=.9),dict(start_s=6,end_s=8,gain=.8)]
    for pref,processed in [('reference',False),('unprocessed',False),('night',True)]:
        assert not run(pref,processed)['timeline']


def test_hdr_photo_on_sdr_page():
    display=dict(pq_output=True,bt2020=True,bits_per_channel=10,hdr_signalling=True)
    page={'format':'sdr','pixels':[[(255,255,255)]*2]}
    photo={'format':'hdr10','pixels':[[(723,723,723)]],'x':1}
    assert composite([page,photo],display)['pixels']==[[(594,594,594),(723,723,723)]]
    for k in display:
        assert display_output(['sdr','hdr10'],{**display,k:False})['output']=='sdr'
    with pytest.raises(ValueError):display_output(['dolby_vision','sdr'],display)
    route=dict(display,owns_pixels=True,linear_compositor=True,layer_formats=['hdr10'],tone_mapped=False)
    mixed=plan({'dynamic_range':'sdr'},route,preference='night')
    assert mixed['output']['composition']['output']=='hdr10'
    assert mixed['output']['owner']=='compositor'
    assert mixed['timeline']==[] and mixed['settings']=={}
    route['layer_formats']=['sdr']
    assert plan({'dynamic_range':'hdr10'},route)['output']['composition']['output']=='hdr10'
    assert plan({'dynamic_range':'dolby_vision'},route)['output']['requires']=='qualified_compositor'


@pytest.mark.asyncio
async def test_router_applies_only_after_readback_and_restores(monkeypatch):
    events=[]
    class Adapter:
        level=50
        async def context(self):return CTX.copy()
        async def read(self,key):return self.level
        async def write(self,key,value):events.append(value);self.level=value
    session=PictureSession(Adapter(),lambda k,v: k=='backlight')
    router=MediaRouter(MediaRouterConfig(picture_preference='adaptive'),picture_session=session,
                       picture_context=lambda item:dict(display=TV,lux=4))
    async def nothing(*args):pass
    async def kodi(method,params=None):
        if method=='VideoLibrary.GetMovieDetails':return {'moviedetails':{'streamdetails':{'video':[{'hdrtype':'sdr'}]}}}
        if method=='Player.Open': events.append('open');return {}
        if method=='Player.GetActivePlayers':return [{'playerid':1,'type':'video'}]
        if method=='Player.GetItem':events.append('read');return {'item':{'id':9,'type':'movie'}}
        raise AssertionError(method)
    for method in ('_ensure_tv_on','_ensure_kodi_ready','_stop_playback'):monkeypatch.setattr(router,method,nothing)
    monkeypatch.setattr(router,'_kodi',kodi)
    item=MediaItem('9','Fixture',2026,'movie','kodi')
    try:
        await router._play_kodi_item(item)
        assert item.playback_evidence['picture']['result']['backlight']['apply']=='verified'
        assert events==['open','read',20]
    finally:
        await router.close_picture()
    assert events[-1]==50
