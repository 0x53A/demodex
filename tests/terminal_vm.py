# /// script
# dependencies = ["playwright"]
# ///
"""Opt-in end-to-end check of VM configuration and Antigravity terminal sessions.

uv run tests/terminal_vm.py BASE.qcow2

Needs KVM, QEMU, Nix, a debug build (target/rust-pwa/debug/demodex), a matching
PWA in DEMODEX_WEB (default web/.rust-dist), and `harmonia-cache` and `virtiofsd`
on PATH. Builds the unfree antigravity-cli package on the host. Never signs in:
it only checks that agy starts, renders and reacts to keys, and that the daemon
reports exit and restart. Uses a disposable data directory and VM.
"""
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(Path(__file__).parent))
from wormhole_client import call  # noqa: E402


def wait(predicate, what, timeout=600):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(2)
    raise AssertionError(f'timed out waiting for {what}')


with tempfile.TemporaryDirectory(prefix='demodex-terminal-') as temporary:
    directory = Path(temporary)
    share = directory / 'share'
    share.mkdir()
    (share / 'from-host.txt').write_text('host')
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    log = (directory / 'daemon.log').open('w+')
    # Long like a real data directory: per-VM socket paths must exceed the
    # 108-byte Unix socket limit to cover the short-alias addressing.
    state_dir = directory / ('long-state-directory-' + 'x' * 40)
    daemon = subprocess.Popen([str(ROOT / 'target/rust-pwa/debug/demodex'), '--bind', f'127.0.0.1:{port}',
                               '--data-dir', str(state_dir), '--vm-image', str(Path(sys.argv[1]).resolve()),
                               '--web-dir', os.environ.get('DEMODEX_WEB', str(ROOT / 'web/.rust-dist'))], stdout=log, stderr=log)
    origin = f'http://127.0.0.1:{port}'
    try:
        token_file = state_dir / 'access-token'
        wait(token_file.exists, 'daemon start', 30)
        token = token_file.read_text().strip()

        def api(operation, mutate=False):
            result = call(origin, token, operation, str(uuid.uuid4()) if mutate else None)
            return result

        vm = api({'CreateEnvironment': {'input': {'name': 'agy', 'memory_mib': 3072, 'cpus': 2, 'internet': False, 'config': {
            'packages': ['antigravity-cli'], 'allow_unfree': True, 'nixpkgs': '', 'host_cache': True, 'keyring': True,
            'shares': [{'host': str(share), 'guest': '/home/worker/share', 'writable': True}]}}}}, True)
        vm_id = vm['id']
        assert vm['pin']['path'].startswith('/nix/store/'), vm

        def environment():
            return next(e for e in api('Environments') if e['id'] == vm_id)
        state = wait(lambda: (e := environment())['status'] in ('running', 'error') and e, 'VM start')
        assert state['status'] == 'running', state
        assert [s['guest'] for s in state['running_shares']] == ['/home/worker/share'], state

        # Live add: a new share is attached and mounted without restarting the VM.
        extra = directory / 'extra'
        extra.mkdir()
        (extra / 'live.txt').write_text('live')
        config = dict(state['config'])
        config['shares'] = config['shares'] + [{'host': str(extra), 'guest': '/home/worker/extra', 'writable': False}]
        updated = api({'UpdateEnvironment': {'id': vm_id, 'config': config, 'refresh_pin': False}}, True)
        assert [s['guest'] for s in updated['running_shares']] == ['/home/worker/share', '/home/worker/extra'], updated
        machine = state_dir / 'environments' / vm_id / 'machine'
        ssh_port = json.loads((machine / 'vm.json').read_text())['ssh_port']
        ssh = ['ssh', '-F', '/dev/null', '-i', str(machine / 'id_ed25519'), '-p', str(ssh_port), '-o', 'BatchMode=yes',
               '-o', 'StrictHostKeyChecking=accept-new', '-o', f'UserKnownHostsFile={directory}/known_hosts', 'worker@127.0.0.1']
        assert subprocess.check_output(ssh + ['cat /home/worker/extra/live.txt']).decode() == 'live'
        assert subprocess.run(ssh + ['touch /home/worker/extra/denied'], capture_output=True).returncode != 0, 'read-only share accepted a write'

        session = api({'CreateTerminalSession': {'input': {'name': 'agy', 'environment_id': vm_id, 'cwd': '/home/worker/share'}}}, True)
        sid = session['id']
        assert session['terminal']['state'] == 'running', session
        try:
            api({'Prompt': {'id': sid, 'text': 'hello'}}, True)
            raise AssertionError('terminal sessions must reject prompts')
        except Exception as error:
            assert 'terminal view' in str(error), error

        from playwright.sync_api import sync_playwright, expect
        with sync_playwright() as pw:
            browser = pw.chromium.launch(executable_path=os.environ.get('CHROME', '/run/current-system/sw/bin/google-chrome'), headless=True, args=['--no-sandbox'])
            page = browser.new_context(viewport={'width': 1280, 'height': 900}).new_page()
            page.goto(origin)
            page.get_by_role('button', name='+ connection', exact=True).click()
            page.get_by_label('Access token').fill(token)
            page.get_by_role('button', name='Save and connect', exact=True).click()
            expect(page.locator('header .indicator')).to_have_text('connected to', timeout=20000)
            page.locator(f'[data-session-id="{sid}"] button.session').first.click()
            screen = page.locator('.terminal-screen')
            expect(screen).to_contain_text('Antigravity', timeout=30000)
            # Keys reach agy: Enter on the login menu shows the sign-in URL.
            screen.click()
            page.keyboard.press('Enter')
            page.locator('.terminal-links summary').click(timeout=20000)
            url = page.locator('.terminal-link code').first.inner_text()
            assert url.startswith('https://accounts.google.com/') and 'state=' in url, url
            page.get_by_role('button', name='Control+C').click()
            page.get_by_role('button', name='Control+C').click()
            wait(lambda: api('Sessions') and next(s for s in api('Sessions') if s['id'] == sid)['terminal']['state'] == 'exited', 'agy exit', 60)
            expect(page.get_by_role('button', name='New conversation')).to_be_visible(timeout=20000)
            page.get_by_role('button', name='New conversation').click()
            wait(lambda: next(s for s in api('Sessions') if s['id'] == sid)['terminal']['state'] == 'running', 'restart', 60)
            # Creating through the dialog closes it and selects the new session.
            before = {s['id'] for s in api('Sessions')}
            page.get_by_role('button', name='+ New Session', exact=True).click()
            dialog = page.get_by_role('dialog', name='New Session', exact=True)
            dialog.get_by_role('button', name='Antigravity CLI', exact=True).click()
            dialog.get_by_role('button', name='Start Antigravity CLI', exact=True).click()
            expect(dialog).to_be_hidden(timeout=20000)
            created = [s['id'] for s in api('Sessions') if s['id'] not in before]
            assert len(created) == 1, created
            expect(page.locator(f'[data-session-id="{created[0]}"] button.session[aria-current]').first).to_be_visible(timeout=10000)
            expect(screen).to_contain_text('Antigravity', timeout=30000)
            api({'Archive': {'id': created[0], 'archived': True}}, True)
            browser.close()

        api({'Archive': {'id': sid, 'archived': True}}, True)
        assert next(s for s in api('Sessions') if s['id'] == sid)['terminal']['state'] == 'stopped'
        assert (share / 'from-host.txt').exists()
        print('PASS: VM packages/cache/share/keyring provisioned, live share add (ro enforced); agy terminal renders, takes keys, exit/restart/archive tracked')
    finally:
        try:
            call(origin, token, {'StopEnvironment': {'id': vm_id}}, str(uuid.uuid4()))
        except Exception:
            pass
        daemon.terminate()
        try:
            daemon.wait(timeout=60)
        except subprocess.TimeoutExpired:
            daemon.kill()
        log.seek(0)
        if sys.exc_info()[0]:
            print(log.read()[-5000:])
