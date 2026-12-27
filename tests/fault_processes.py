#!/usr/bin/env python3
"""Real local IPC/process faults; mock hosts do NOT establish native pixel removal."""
import os, sys, json, socket, struct, subprocess, tempfile, time, signal, multiprocessing, stat
# This Linux fault harness relies on an inherited process image. Python 3.14's
# forkserver default would re-import its executable test body in the child.
MP=multiprocessing.get_context('fork')
BIN=sys.argv[1] if len(sys.argv)>1 else 'target/debug/jcompaniond'
os.environ['XDG_SESSION_ID']='eva-fault-test'
os.environ.pop('SSH_CONNECTION',None)
os.environ.pop('SSH_TTY',None)
# /proc/PID/environ reflects process-start environment: launch this test with XDG_SESSION_ID.
assert b'XDG_SESSION_ID=eva-fault-test' in open('/proc/self/environ','rb').read(), 'run with XDG_SESSION_ID=eva-fault-test'
class Host:
 def __init__(self,path,name):
  self.s=socket.socket(socket.AF_UNIX);self.s.connect(path);self.name=name;self.boot='';self.seq=0
  self.send({'type':'hello','host':{'id':name,'incarnation':1,'surface_id':'s','retirement':'native_presented'}})
  self.boot=self.read()['boot_id'];self.read()
 def send(self,b):
  self.seq+=1;e=dict(protocol_version=1,event_id=f'{self.name}-{self.seq}',source_id=self.name,source_seq=self.seq,boot_id=self.boot,session_id='eva-fault-test',body=b);raw=json.dumps(e).encode();self.s.sendall(struct.pack('>I',len(raw))+raw)
 def read(self,timeout=2):
  self.s.settimeout(timeout)
  def exact(n):
   b=b''
   while len(b)<n:
    p=self.s.recv(n-len(b))
    if not p:raise EOFError()
    b+=p
   return b
  return json.loads(exact(struct.unpack('>I',exact(4))[0]))
 def until(self,kind,timeout=2):
  end=time.monotonic()+timeout
  while time.monotonic()<end:
   r=self.read(end-time.monotonic())
   if r['type']==kind:return r
  raise AssertionError(kind)
 def geometry(self):
  r=dict(x=0.,y=0.,width=500.,height=500.)
  self.send(dict(type='geometry',revision=1,viewport=r,candidates=[r],exclusions=[]))
 def acquire(self):
  self.geometry();self.send({'type':'recall'});p=self.until('prepare');self.send(dict(type='prepared',epoch=p['epoch']));return self.until('grant')['token']
def child(path,pipe):
 h=Host(path,'old');token=h.acquire();pipe.send(token)
 while True:
  cmd=pipe.recv()
  if cmd=='retire':
   r=h.until('revoke');h.send(dict(type='retired',token=r['token'],presentation_serial=2));pipe.send('retired')
  elif cmd=='close':h.s.close();return

def launch(profile,path):
 env=os.environ.copy();env['EVA_COMPANION_SOCKET']=path;env.pop('EVA_COMPANION_REQUIRE_COMPOSITOR',None);env.pop('EVA_COMPANION_COMPOSITOR_ONLY',None)
 p=subprocess.Popen([BIN,profile],env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE)
 for _ in range(200):
  if p.poll() is not None:raise RuntimeError(p.stderr.read().decode())
  if os.path.exists(path):
   try:s=socket.socket(socket.AF_UNIX);s.connect(path);s.close();return p
   except OSError:pass
  time.sleep(.01)
 raise AssertionError('daemon startup')

# The first checkpoint must never replace a live listener with a regular file.
# A bad override must leave the profile usable for a subsequent valid launch.
with tempfile.TemporaryDirectory() as profile:
 for name in ('residence.json', 'residence.next', 'profile.sock', 'memory.sqlite', 'eva.lock',
              'plans-handoff.json', 'plans-handoff.next'):
  path=os.path.join(profile,name)
  result=subprocess.run([BIN,profile],env={**os.environ,'EVA_COMPANION_SOCKET':path},capture_output=True,timeout=3)
  assert result.returncode!=0 and b'conflict' in result.stderr, (name,result.stderr)
  assert not os.path.lexists(path) and not os.path.exists(profile+'/residence.json')
 path=profile+'/eva.sock'
 daemon=launch(profile,path)
 try:
  peer=Host(path,'after-invalid-override')
  peer.s.close()
  assert stat.S_ISSOCK(os.lstat(path).st_mode)
  assert stat.S_ISREG(os.lstat(profile+'/residence.json').st_mode)
 finally:
  daemon.terminate();daemon.wait(timeout=3)
print('PASS: conflicting socket overrides refused before bind, subsequent valid launch reached handshake')

# Validate every daemon lock before replacing even a known stale socket.
# A bad lock must remain available for local inspection.
for location in ('profile', 'runtime', 'socket'):
 for kind in ('fifo', 'directory', 'symlink', 'hardlink', 'public', 'read-only'):
  with tempfile.TemporaryDirectory() as d:
   profile=d+'/profile';runtime=d+'/jcompanion'
   os.mkdir(profile,0o700);os.mkdir(runtime,0o700)
   path=runtime+'/eva.sock'
   with socket.socket(socket.AF_UNIX) as endpoint:
    endpoint.bind(path);os.chmod(path,0o600)
   stale=os.lstat(path)
   lock={'profile':profile+'/profile.lock','runtime':runtime+'/profile.lock',
         'socket':runtime+'/eva.lock'}[location]
   other=d+'/preserve'
   with open(other,'wb') as f:f.write(b'preserve')
   os.chmod(other,0o600)
   if kind=='fifo':os.mkfifo(lock,0o600)
   elif kind=='directory':os.mkdir(lock,0o700)
   elif kind=='symlink':os.symlink(other,lock)
   elif kind=='hardlink':os.link(other,lock)
   else:
    with open(lock,'wb') as f:f.write(b'lock')
    os.chmod(lock,0o644 if kind=='public' else 0o400)
   before=os.lstat(lock)
   result=subprocess.run([BIN,profile],capture_output=True,timeout=3,
                         env={'XDG_SESSION_ID':'eva-fault-test','XDG_RUNTIME_DIR':d})
   assert result.returncode==1 and b'lock must be' in result.stderr,(location,kind,result.stderr)
   assert os.path.samestat(before,os.lstat(lock)) and os.path.samestat(stale,os.lstat(path))
   assert not os.path.lexists(profile+'/residence.json')
   with open(other,'rb') as f:assert f.read()==b'preserve'
print('PASS: unsafe profile, runtime and socket locks refused before stale socket cleanup')

# Every persisted startup authority must reject a FIFO without waiting for a
# writer. A complete IPC handshake proves the coordinator reached its loop.
for journal in ('residence.json', 'operations.json', 'goals.json',
                'task-authority.json', 'plans.json', 'dialogue-index.json',
                'dialogue-events.json'):
 with tempfile.TemporaryDirectory() as d:
  profile=d+'/profile';path=d+'/eva.sock';os.mkdir(profile,0o700)
  fifo=profile+'/'+journal;os.mkfifo(fifo,0o600)
  if journal=='residence.json':
   result=subprocess.run([BIN,profile],env={**os.environ,'EVA_COMPANION_SOCKET':path},capture_output=True,timeout=3)
   assert result.returncode!=0 and b'fail-closed' in result.stderr, result.stderr
  else:
   daemon=launch(profile,path)
   try:
    peer=Host(path,'fifo-recovery');peer.s.close()
   finally:
    daemon.terminate();daemon.wait(timeout=3)
  assert stat.S_ISFIFO(os.lstat(fifo).st_mode), journal+' was replaced'
print('PASS: seven startup journals reject FIFOs without blocking or replacing evidence')

def wait_for_phase(profile, phase):
    deadline = time.monotonic() + 3
    while time.monotonic() < deadline:
        with open(profile + '/residence.json') as checkpoint:
            state = json.load(checkpoint)
        if state['phase'] == phase:
            return state
        time.sleep(.01)
    raise AssertionError(f'coordinator did not reach {phase}')


def check_unread_grant():
    """Lose a durable grant before the receiving GUI can observe its token."""
    from withdrawal_contracts import ModernPeer

    with tempfile.TemporaryDirectory() as root:
        profile = root + '/profile'
        path = root + '/eva.sock'
        daemon = launch(profile, path)
        peers = []
        try:
            first = ModernPeer(path, 'unread')
            peers.append(first)
            first.activate()
            first.geometry()
            first.send(dict(type='recall'))
            epoch = first.until('prepare')['epoch']
            first.send(dict(type='prepared', epoch=epoch))
            # Read the durable checkpoint, never the queued grant.
            old = wait_for_phase(profile, 'granted')['possible_body']
            assert old['epoch'] == epoch and old['boot_id'] == first.boot
            daemon.kill()
            daemon.wait(timeout=3)
            first.close()
            daemon = launch(profile, path)
            returning = ModernPeer(path, 'unread')
            peers.append(returning)
            assert returning.boot != first.boot and returning.nonce != first.nonce
            returning.send(dict(type='activate_host', connection_nonce=returning.nonce))
            assert returning.until('revoke')['token'] == old
            assert returning.until('operation_error')['reason'] == 'old_surface_clearance_required'
            assert wait_for_phase(profile, 'recovery_blocked')['possible_body'] == old
            returning.retire(old, serial=2)
            returning.activate()
            replacement = returning.acquire()
            assert replacement['boot_id'] == returning.boot and replacement['epoch'] > epoch
        finally:
            for peer in peers:
                peer.close()
            daemon.terminate()
            daemon.wait(timeout=3)


check_unread_grant()
print('PASS: restart after an unread grant requires exact clearance before re-admission')


def check_owner_loss_after_prepare(ready):
    """A disconnected owner still needs proof. Only Prepared confirms a destination."""
    with tempfile.TemporaryDirectory() as root:
        profile = root + '/profile'
        path = root + '/eva.sock'
        daemon = launch(profile, path)
        hosts = []

        def connect(name):
            host = Host(path, name)
            hosts.append(host)
            return host

        try:
            owner = connect('owner')
            token = owner.acquire()
            target = connect('target')
            target.geometry()
            target.send(dict(type='recall'))
            epoch = target.until('prepare')['epoch']
            if ready:
                target.send(dict(type='prepared', epoch=epoch))
                assert owner.until('revoke')['token'] == token
            owner.s.close()
            assert wait_for_phase(profile, 'recovery_blocked')['possible_body'] == token
            returning = connect('owner')
            assert returning.until('revoke')['token'] == token
            returning.send(dict(type='retired', token=token, presentation_serial=1))
            assert returning.until('retirement_accepted')['token'] == token

            if not ready:
                # The exact clearance alone must never grant an unprepared target.
                assert wait_for_phase(profile, 'unplaced')['possible_body'] is None
                target.send(dict(type='recall'))
                retry = target.until('prepare')['epoch']
                assert retry > epoch
                target.send(dict(type='prepared', epoch=epoch))
                assert target.until('operation_error')['reason'] == 'stale_prepare'
                epoch = retry
                target.send(dict(type='prepared', epoch=epoch))
            replacement = target.until('grant')['token']
            assert replacement['host_id'] == 'target' and replacement['epoch'] == epoch
            assert wait_for_phase(profile, 'granted')['possible_body'] == replacement
        finally:
            for host in hosts:
                host.s.close()
            daemon.terminate()
            daemon.wait(timeout=3)

for ready in (False, True):
    check_owner_loss_after_prepare(ready)
print('PASS: owner loss before and after Prepared requires exact clearance and a ready target')

with tempfile.TemporaryDirectory() as d:
 profile=d+'/profile';path=d+'/eva.sock';os.chmod(d,0o700)
 daemon=launch(profile,path);parent,pipe=MP.Pipe();old=MP.Process(target=child,args=(path,pipe));old.start();token=parent.recv()
 try:
  # Exclusive profile lock must reject another daemon, never unlink socket.
  duplicate=subprocess.run([BIN,profile],env={**os.environ,'EVA_COMPANION_SOCKET':path},capture_output=True);assert duplicate.returncode!=0
  os.kill(old.pid,signal.SIGSTOP)
  new=Host(path,'new');new.geometry();new.send({'type':'recall'});p=new.until('prepare');new.send(dict(type='prepared',epoch=p['epoch']))
  deadline=time.monotonic()+.4
  while time.monotonic()<deadline:
   try:assert new.read(.05)['type']!='grant'
   except socket.timeout:pass
  journal=json.load(open(profile+'/residence.json'));assert journal['revoke_intent'] and journal['possible_body']==token
  # No lease expiry or PID responsiveness permits grant.
  os.kill(old.pid,signal.SIGCONT);parent.send('retire');assert parent.recv()=='retired';newtoken=new.until('grant')['token'];assert newtoken['epoch']>token['epoch']
  # Daemon SIGKILL after grant must recover exact old possible-body token.
  daemon.kill();daemon.wait();new.s.close();parent.send('close');old.join(2)
  daemon=launch(profile,path);recovery=Host(path,'new');revoke=recovery.until('revoke');assert revoke['token']==newtoken
  contender=Host(path,'third');contender.geometry();contender.send({'type':'recall'})
  deadline=time.monotonic()+.2
  while time.monotonic()<deadline:
   try: assert contender.read(.03)['type'] not in ('prepare','grant')
   except socket.timeout: pass
  bad=dict(newtoken);bad['boot_id']='forged';recovery.send(dict(type='retired',token=bad,presentation_serial=3));assert recovery.until('operation_error')['reason']=='invalid_retirement_proof'
  recovery.send(dict(type='retired',token=newtoken,presentation_serial=3));time.sleep(.05)
  p=contender.until('prepare');contender.send(dict(type='prepared',epoch=p['epoch']));assert contender.until('grant')['token']['boot_id']!=newtoken['boot_id']
  # Disconnect retains possible body; no autonomous reassignment.
  contender.s.close();time.sleep(.05);assert json.load(open(profile+'/residence.json'))['phase']=='recovery_blocked'
  print('PASS: real IPC, exclusive lock, SIGSTOP block, exact retirement, daemon SIGKILL recovery, stale-proof rejection, disconnect fail-closed')
 finally:
  if old.is_alive():os.kill(old.pid,signal.SIGCONT);old.terminate();old.join()
  daemon.terminate();daemon.wait()
