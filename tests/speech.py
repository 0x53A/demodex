# /// script
# dependencies = ["websockets>=15", "playwright"]
# ///
"""Opt-in spoken replies with real Codex, mock inference and a mock TTS socket.

Two browser tabs view one session: enabling in tab A registers a listener,
adds the enabled hint and permits demodex.speak; only tab A auto-plays, tab B
can play manually. Closing tab A unregisters it, so the next turn carries the
disabled hint and speak fails. No paid inference or real TTS.
"""
import gzip, json, os, re, socket, socketserver, struct, subprocess, tempfile, threading, time
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from wormhole_client import call

ROOT=Path(__file__).resolve().parents[1]
BIN=os.environ.get('DEMODEX_BIN',str(ROOT/'target/rust-pwa/debug/demodex'))
WEB=os.environ.get('DEMODEX_WEB',str(ROOT/'web/.rust-dist'))
SPOKEN='Hello from the speech fixture'
hits=[];tts=[]

def wav(samples=1600):
    data=b'\0\0'*samples
    return b'RIFF'+struct.pack('<I',36+len(data))+b'WAVEfmt '+struct.pack('<IHHIIHH',16,1,1,16000,32000,2,16)+b'data'+struct.pack('<I',len(data))+data

def sse(item):
    events=[{'type':'response.created','response':{'id':'r','status':'in_progress','output':[]}},
        {'type':'response.output_item.added','output_index':0,'item':item},
        {'type':'response.output_item.done','output_index':0,'item':item},
        {'type':'response.completed','response':{'id':'r','status':'completed','output':[item],'usage':{'input_tokens':5,'output_tokens':5,'total_tokens':10}}}]
    return ''.join('data: '+json.dumps(e)+'\n\n' for e in events).encode()

class Inference(BaseHTTPRequestHandler):
    def log_message(self,*a):pass
    def do_POST(self):
        data=self.rfile.read(int(self.headers['Content-Length']))
        if self.headers.get('Content-Encoding')=='gzip':data=gzip.decompress(data)
        body=json.loads(data);hits.append(body)
        last=body['input'][-1]
        if last.get('type')=='function_call_output':
            item={'type':'message','id':f'msg{len(hits)}','role':'assistant','status':'completed','content':[{'type':'output_text','text':'Written reply','annotations':[]}]}
        elif 'SPEAK' in json.dumps(last):
            item={'type':'function_call','id':f'fc{len(hits)}','call_id':f'call{len(hits)}','namespace':'demodex','name':'speak','arguments':json.dumps({'text':SPOKEN})}
        else:
            item={'type':'message','id':f'msg{len(hits)}','role':'assistant','status':'completed','content':[{'type':'output_text','text':'Plain reply','annotations':[]}]}
        payload=sse(item)
        self.send_response(200);self.send_header('Content-Type','text/event-stream');self.send_header('Content-Length',str(len(payload)));self.end_headers();self.wfile.write(payload)

class Tts(BaseHTTPRequestHandler):
    def address_string(self):return 'unix'
    def log_message(self,*a):pass
    def do_POST(self):
        body=json.loads(self.rfile.read(int(self.headers['Content-Length'])));tts.append((self.path,body))
        audio=wav()
        self.send_response(200);self.send_header('Content-Type','audio/wav');self.send_header('Content-Length',str(len(audio)));self.end_headers();self.wfile.write(audio)
class UnixServer(socketserver.ThreadingMixIn,socketserver.UnixStreamServer):
    daemon_threads=True
    def get_request(self):
        conn,_=super().get_request();return conn,('unix',0)

def wait_until(fn,what='fixture'):
    for _ in range(400):
        if fn():return
        time.sleep(.1)
    raise AssertionError(f'Timed out waiting for {what}')

def settle():
    while True:
        count=len(hits);time.sleep(2)
        if len(hits)==count:return

def outputs(body):return [json.dumps(i) for i in body['input'] if i.get('type')=='function_call_output']

with tempfile.TemporaryDirectory(prefix='demodex-speech-') as tmp:
    root=Path(tmp);profile=root/'profile';workspace=root/'workspace';data=root/'state'
    for p in (profile,workspace):p.mkdir()
    server=ThreadingHTTPServer(('127.0.0.1',0),Inference);threading.Thread(target=server.serve_forever,daemon=True).start()
    tts_socket=root/'tts.sock';tts_server=UnixServer(str(tts_socket),Tts);threading.Thread(target=tts_server.serve_forever,daemon=True).start()
    (root/'tts.json').write_text(json.dumps({'socket':str(tts_socket),'model':'fixture-model','voice':'fixture-voice','voice_description':'The fixture narrator','max_characters':64}))
    catalogue=json.loads(subprocess.check_output(['codex','debug','models','--bundled'],env={**os.environ,'CODEX_HOME':str(profile)}))
    model=catalogue['models'][0].copy();model.update(slug='gpt-fixture',tool_mode='direct',use_responses_lite=False,supports_search_tool=False)
    (profile/'models.json').write_text(json.dumps({'models':[model]}))
    (profile/'config.toml').write_text(f'''model="gpt-fixture"
model_provider="fixture"
model_catalog_json={json.dumps(str(profile/'models.json'))}
[model_providers.fixture]
name="Fixture"
base_url="http://127.0.0.1:{server.server_port}/v1"
wire_api="responses"
requires_openai_auth=false
supports_websockets=false
''')
    with socket.socket() as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
    with (root/'daemon.log').open('w+') as log:
        process=subprocess.Popen([BIN,'--data-dir',str(data),'--bind',f'127.0.0.1:{port}','--host-workspace',str(workspace),'--codex-home',str(profile),'--web-dir',WEB,'--tts-config',str(root/'tts.json')],stdout=log,stderr=log)
        try:
            wait_until(lambda:(data/'access-token').exists())
            token=(data/'access-token').read_text().strip()
            def api(op,receipt=None):return call(f'http://127.0.0.1:{port}',token,op,receipt)
            wait_until(lambda:process.poll() is None and api('Sessions') is not None)
            assert api('Runtime')['speech']['configured'] is True
            s=api({'CreateSession':{'input':{'name':'Speech fixture','targets':[{'id':'host','cwd':str(workspace)}],'sandbox':'read-only'}}})
            sid=s['id']
            speech=lambda:api({'Detail':{'id':sid}})['controls']['speech']
            assert speech()=={'tool':True,'listeners':0,'announced':False},speech()
            def turn(text):
                before=len(hits);api({'Prompt':{'id':sid,'text':text}})
                wait_until(lambda:len(hits)>before,'turn')
                settle()
                return hits[before:]
            # No listener: no hint, speak is rejected without synthesis.
            first=turn('SPEAK without listener')
            assert 'demodex-speech' not in json.dumps(first[0]['input'][-1]),first[0]['input'][-1]
            assert any('No Demodex viewer' in o or 'disabled' in o for o in outputs(hits[-1])),outputs(hits[-1])
            assert not tts
            from playwright.sync_api import sync_playwright, expect
            with sync_playwright() as pw:
                browser=pw.chromium.launch(executable_path=os.environ.get('CHROME','/run/current-system/sw/bin/google-chrome'),headless=True,args=['--no-sandbox','--autoplay-policy=no-user-gesture-required'])
                context=browser.new_context(viewport={'width':390,'height':844})
                context.add_init_script('window.__played=[];const p=HTMLMediaElement.prototype.play;HTMLMediaElement.prototype.play=function(){if(!String(this.src).startsWith("data:audio/wav;base64,UklGRiQAAAB"))window.__played.push(this.src);return p.call(this)}')
                a=context.new_page();a.goto(f'http://127.0.0.1:{port}')
                a.get_by_role('button',name='+ connection',exact=True).click()
                a.get_by_label('Access token').fill(token)
                a.get_by_role('button',name='Save and connect',exact=True).click()
                expect(a.locator('header .indicator')).to_have_text('connected to',timeout=20000)
                a.locator(f'[data-session-id="{sid}"]').first.click()
                expect(a.locator('article.speech')).to_have_count(1,timeout=20000)
                a.get_by_label('Speak replies').check()
                wait_until(lambda:speech()['listeners']==1,'listener A')
                b=context.new_page();b.goto(f'http://127.0.0.1:{port}')
                b.locator('.connection .connection-open').first.click()
                expect(b.locator('header .indicator')).to_have_text('connected to',timeout=20000)
                b.locator(f'[data-session-id="{sid}"]').first.click()
                expect(b.locator('.composer-speech')).to_contain_text('on elsewhere',timeout=20000)
                expect(b.get_by_label('Speak replies')).not_to_be_checked()
                assert speech()['listeners']==1
                # Tab A sends: enabled hint follows user text, speak synthesizes.
                before=len(hits)
                a.locator('#prompt').fill('SPEAK please')
                a.get_by_role('button',name='Send',exact=True).click()
                wait_until(lambda:len(hits)>=before+2,'speak turn');settle()
                user=hits[before]['input'][-1]
                assert user['content'][0]['text']=='SPEAK please' and 'state=\\"enabled\\"' in json.dumps(user) and 'voice is: The fixture narrator' in json.dumps(user),user
                assert any('"spoken\\\\": true' in o or 'spoken' in o for o in outputs(hits[before+1])),outputs(hits[before+1])
                assert tts[-1][0]=='/v1/audio/speech' and tts[-1][1]['input']==SPOKEN and tts[-1][1]['voice']=='fixture-voice',tts
                for page in (a,b):
                    expect(page.locator('article.speech .speech-text').last).to_have_text(SPOKEN,timeout=20000)
                    expect(page.locator('article.user .speech-note').last).to_have_text('Spoken replies requested')
                    assert 'demodex-speech' not in page.locator('article.user').last.inner_text()
                expect(a.locator('article.speech').last.get_by_role('button',name='Play spoken reply')).to_be_visible()
                wait_until(lambda:len(a.evaluate('window.__played'))==1,'auto-play in tab A')
                time.sleep(1.5)
                assert a.evaluate('window.__played').__len__()==1
                assert b.evaluate('window.__played')==[],'Tab B auto-played'
                b.locator('article.speech').last.get_by_role('button',name='Play spoken reply').click()
                wait_until(lambda:len(b.evaluate('window.__played'))==1,'manual play in tab B')
                player=b.locator('article.speech').last.locator('.speech-player')
                expect(player.locator('.speech-time')).to_have_text(re.compile(r'^\d+:\d\d / \d+:\d\d$'))
                # The short clip ends; the toggle returns to Play and replays the loaded clip.
                expect(player.get_by_role('button',name='Play spoken reply')).to_be_enabled(timeout=10000)
                expect(player.locator('.speech-seek')).to_be_enabled()
                player.get_by_role('button',name='Play spoken reply').click()
                wait_until(lambda:len(b.evaluate('window.__played'))==2,'replay in tab B')
                assert speech()['announced'] is True
                # Tab A goes away: its listener drops; B never enabled.
                a.close()
                wait_until(lambda:speech()['listeners']==0,'listener drop')
                last=turn('SPEAK after close')
                assert 'state=\\"disabled\\"' in json.dumps(last[0]['input'][-1]),last[0]['input'][-1]
                assert any('disabled' in o for o in outputs(last[-1])),outputs(last[-1])
                assert speech()['announced'] is False
                expect(b.locator('article.user .speech-note').last).to_have_text('Spoken replies turned off',timeout=20000)
                assert len(tts)==1,'Disabled speak synthesized audio'
                assert b.evaluate('document.documentElement.scrollWidth <= innerWidth')
                browser.close()
            # Plain turns after an announced disable carry no further hints.
            plain=turn('plain turn')
            assert 'demodex-speech' not in json.dumps(plain[0]['input'][-1])
            clips=list((data/'speech').glob('*.wav'))
            assert len(clips)==1 and oct(clips[0].stat().st_mode&0o777)=='0o600',clips
            print('PASS: speech opt-in, hints, per-tab auto-play, manual playback, listener drop and disabled tool; no inference')
        finally:
            process.terminate()
            try:process.wait(timeout=20)
            except subprocess.TimeoutExpired:process.kill();process.wait()
            server.shutdown();tts_server.shutdown()
