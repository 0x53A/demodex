# /// script
# dependencies = ["websockets>=15", "playwright"]
# ///
"""Per-provider New Session default models: Server Settings editor, validation,
preselection and manual override. Real Codex catalogue; no inference."""
import json, os, socket, subprocess, tempfile, time
from pathlib import Path
from playwright.sync_api import sync_playwright, expect
from wormhole_client import call

ROOT=Path(__file__).resolve().parents[1]
BIN=os.environ.get('DEMODEX_BIN',str(ROOT/'target/rust-pwa/debug/demodex'))
def wait_until(fn,what='fixture'):
    for _ in range(300):
        try:
            if fn():return
        except Exception:pass
        time.sleep(.1)
    raise AssertionError(f'Timed out waiting for {what}')

with tempfile.TemporaryDirectory(prefix='demodex-default-models-') as tmp:
    root=Path(tmp);profile=root/'profile';workspace=root/'workspace';data=root/'state'
    for p in (profile,workspace):p.mkdir()
    catalog=subprocess.check_output(['codex','debug','models','--bundled'],env={**os.environ,'CODEX_HOME':str(profile)})
    (profile/'models_cache.json').write_bytes(catalog)
    with socket.socket() as sock:sock.bind(('127.0.0.1',0));port=sock.getsockname()[1]
    with (root/'daemon.log').open('w+') as log:
        process=subprocess.Popen([BIN,'--data-dir',str(data),'--bind',f'127.0.0.1:{port}','--host-workspace',str(workspace),'--codex-home',str(profile),'--web-dir',os.environ.get('DEMODEX_WEB',str(ROOT/'web/.rust-dist'))],stdout=log,stderr=log)
        try:
            wait_until(lambda:(data/'access-token').exists())
            token=(data/'access-token').read_text().strip()
            api=lambda op,receipt=None:call(f'http://127.0.0.1:{port}',token,op,receipt)
            wait_until(lambda:api('Runtime') is not None,'daemon')
            models=api('RuntimeModels')['data'] if isinstance(api('RuntimeModels'),dict) else None
            assert models and len(models)>=2,models
            target=models[1];effort=target['supportedReasoningEfforts'][0]['reasoningEffort']
            def reject(op,text):
                try:api(op)
                except AssertionError as e:assert text in str(e),e
                else:raise AssertionError('Invalid defaults accepted')
            reject({'SetDefaultModels':{'settings':{'codex':{'model':'missing-model','effort':effort},'claude':None,'preferred':'codex'}}},'missing-model')
            reject({'SetDefaultModels':{'settings':{'codex':{'model':target['model'],'effort':'nonsense'},'claude':None,'preferred':'codex'}}},'nonsense')
            with sync_playwright() as pw:
                browser=pw.chromium.launch(executable_path=os.environ.get('CHROME','/run/current-system/sw/bin/google-chrome'),headless=True,args=['--no-sandbox'])
                page=browser.new_page(viewport={'width':390,'height':844})
                page.goto(f'http://127.0.0.1:{port}')
                page.get_by_role('button',name='+ connection',exact=True).click()
                page.get_by_label('Access token').fill(token)
                page.get_by_role('button',name='Save and connect',exact=True).click()
                expect(page.locator('header .indicator')).to_have_text('connected to',timeout=20000)
                page.get_by_role('button',name='Server settings',exact=True).click()
                settings=page.get_by_role('dialog',name='Server settings',exact=True)
                group=settings.get_by_role('group',name='Codex default')
                group.get_by_label('Codex default model').select_option(target['model'])
                group.get_by_label('Codex default effort').select_option(effort)
                settings.get_by_role('button',name='Save default models',exact=True).click()
                wait_until(lambda:api('Runtime')['default_models']['codex']['model']==target['model'],'saved defaults')
                saved=api('Runtime')['default_models']
                assert saved['codex']['effort']==effort and saved['claude'] is None and saved['preferred']=='codex',saved
                expect(settings.get_by_role('button',name='Save default models',exact=True)).to_be_disabled()
                settings.get_by_role('button',name='Close',exact=True).click()
                page.get_by_role('button',name='+ New Session',exact=True).click()
                creation=page.get_by_role('dialog',name='New Session',exact=True)
                expect(creation.get_by_label('Model',exact=True)).to_have_value(target['model'],timeout=20000)
                expect(creation.locator('.default-model-note')).to_be_visible()
                creation.get_by_label('Model',exact=True).select_option(models[0]['model'])
                expect(creation.locator('.default-model-note')).to_have_count(0)
                creation.get_by_role('button',name='Close',exact=True).click()
                page.get_by_role('button',name='+ New Session',exact=True).click()
                expect(creation.get_by_label('Model',exact=True)).to_have_value(target['model'],timeout=20000)
                creation.get_by_role('button',name='Close',exact=True).click()
                page.get_by_role('button',name='Server settings',exact=True).click()
                group.get_by_label('Codex default model').select_option('')
                settings.get_by_role('button',name='Save default models',exact=True).click()
                expect(settings.get_by_role('button',name='Save default models',exact=True)).to_be_disabled()
                settings.get_by_role('button',name='Close',exact=True).click()
                page.get_by_role('button',name='+ New Session',exact=True).click()
                expect(creation.get_by_label('Model',exact=True)).to_have_value('',timeout=20000)
                expect(creation.locator('.default-model-note')).to_have_count(0)
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
                browser.close()
            print('PASS: default model validation, Server Settings editor, New Session preselection and override; no inference')
        finally:
            process.terminate()
            try:process.wait(timeout=20)
            except subprocess.TimeoutExpired:process.kill();process.wait()
