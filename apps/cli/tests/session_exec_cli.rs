//! Real same-Execution sandbox and PTY contracts. No host PID/namespace joining.
#![cfg(target_os = "linux")]
use std::process::Command;

const CASE: &str = r#"
import os, pathlib, subprocess, sys, time, json, pty, select, signal, termios, fcntl, struct
binary, root, mode = sys.argv[1:]
root=pathlib.Path(root); project=root/'project'; project.mkdir()
home=root/'home'; home.mkdir(); stage=root/'stage'
env={'PATH':os.environ['PATH'],'HOME':str(home),'TERM':'xterm-256color','PVISOR_RUN_HOME':str(root/'runs')}
def cli(*args, **kw):
    return subprocess.run([binary,*map(str,args)],cwd=project,env=env,capture_output=True,text=True,timeout=10,**kw)
def review(target):
    result=cli('review',target,'--json')
    assert result.returncode==0, result.stderr
    return json.loads(result.stdout)
def discard(target, inventory):
    token=inventory['review_context']['review_id']
    assert token, inventory['review_context']
    return cli('drop',target,'--reviewed',token)
def state():
    r=cli('status',stage,'--lifecycle','--json')
    return json.loads(r.stdout) if r.returncode==0 else {}
script="for ns in mnt net pid user; do readlink /proc/self/ns/$ns > $ns.txt; done; printf main > main.txt; exec sleep 60"
config=root/'host.toml'
config.write_text('[run]\nexecutor = "host"\nprofile = "safe"\n')
run=subprocess.Popen([binary,'run','--config',str(config),'--no-agent-defaults',
    '--overlaynet-deny-all','--stdio','capture','--stage',str(stage),'--','sh','-c',script],
    cwd=project,env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
try:
    deadline=time.monotonic()+10
    while state().get('state')!='running':
        assert run.poll() is None, run.communicate()
        assert time.monotonic()<deadline, 'Session never became running'
        time.sleep(.02)
    if mode=='ordinary':
        r=cli('exec',stage,'sh','-c',
            'i=0; while ! test "$(cat main.txt 2>/dev/null)" = main; do i=$((i+1)); test "$i" -lt 500 || exit 30; sleep .01; done; '
            'for ns in mnt net pid user; do test "$(readlink /proc/self/ns/$ns)" = "$(cat $ns.txt)" || exit 31; done; '
            'cat main.txt; printf child > child.txt; exit 7')
        assert r.returncode==7 and r.stdout=='main', (r.returncode,r.stdout,r.stderr)
        assert not list(project.iterdir()), list(project.iterdir())
        assert state()['state']=='running', state()
        r=cli('exec','-i',stage,'sh','-c','read value; printf "GOT:%s" "$value"',input='hello\n')
        assert r.returncode==0 and r.stdout=='GOT:hello', (r.stdout,r.stderr)
        r=cli('exec',stage,'sh','-c','sleep 6; printf still-connected')
        assert r.returncode==0 and r.stdout=='still-connected', (r.stdout,r.stderr)
        outside=root/'outside'; outside.mkdir(); (outside/'secret').write_text('unchanged')
        r=cli('exec',stage,'sh','-c',
            'test ! -e "$1"; ! (printf bad > "$1")','sh',str(outside/'secret'))
        assert r.returncode==0 and (outside/'secret').read_text()=='unchanged', (r.stdout,r.stderr)
        r=cli('exec',stage,'python3','-c',
            'import os; links=[]\nfor fd in os.listdir("/proc/self/fd"):\n try: links.append(os.readlink("/proc/self/fd/"+fd))\n except FileNotFoundError: pass\nassert not any(x.startswith("socket:") for x in links), links')
        assert r.returncode==0, (r.stdout,r.stderr)
        daemon='import os,time\nif os.fork()==0:\n os.setsid()\n if os.fork()==0:\n  print(os.getpid(),flush=True);time.sleep(60)\n os._exit(0)\ntime.sleep(60)'
        execution=subprocess.Popen([binary,'exec',str(stage),'python3','-c',daemon],
            cwd=project,env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
        try:
            ready,_,_=select.select([execution.stdout],[],[],5)
            assert ready, 'exec daemon never started'
            child=int(execution.stdout.readline().strip())
            execution.terminate(); execution.wait(timeout=5)
            deadline=time.monotonic()+5
            while True:
                r=cli('exec',stage,'sh','-c','kill -0 "$1" 2>/dev/null','sh',str(child))
                if r.returncode!=0: break
                assert time.monotonic()<deadline, 'disconnected exec leaked an owned daemon'
                time.sleep(.05)
            assert state()['state']=='running'
        finally:
            if execution.poll() is None: execution.kill(); execution.wait()
            execution.stdout.close(); execution.stderr.close()
        # Omitted file/ledger counts are unknown, not fabricated zero.
        light=state()
        assert light['detail']=='lifecycle' and 'filesystem' not in light, light
        assert 'workspace_checkpoint_count' not in light
        assert light['exec_supported'] is True
        # A growing upper tree must not turn lifecycle polling into inventory
        # output or manufacture counts. These are disposable fixture files.
        r=cli('exec',stage,'python3','-c',
            'import pathlib; p=pathlib.Path("many"); p.mkdir(); '
            '[(p/str(i)).write_text("x") for i in range(2048)]')
        assert r.returncode==0, (r.stdout,r.stderr)
        for _ in range(3):
            r=cli('status',stage,'--lifecycle','--json')
            observed=json.loads(r.stdout)
            assert observed['state']=='running' and observed['exec_supported']
            assert 'filesystem' not in observed and len(r.stdout)<16384, observed
        assert not list(project.iterdir())
    elif mode=='overlap':
        peer_project=root/'peer-project'; peer_project.mkdir(); peer_stage=root/'peer-stage'
        peer=subprocess.Popen([binary,'run','--config',str(config),'--no-agent-defaults',
            '--overlaynet-deny-all','--stdio','capture','--stage',str(peer_stage),'--','sleep','60'],
            cwd=peer_project,env=env,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True)
        try:
            deadline=time.monotonic()+10
            while True:
                r=cli('status',peer_stage,'--lifecycle','--json')
                if r.returncode==0 and json.loads(r.stdout)['state']=='running': break
                assert peer.poll() is None, peer.communicate()
                assert time.monotonic()<deadline, (r.returncode,r.stdout,r.stderr)
                time.sleep(.02)
            assert cli('exec',peer_stage,'true').returncode==0
            assert cli('kill',stage,'--json').returncode==0
            run.communicate(timeout=60)
            dropped=discard(stage,review(stage))
            assert dropped.returncode==0, (dropped.stdout,dropped.stderr)
            peer_status=json.loads(cli('status',peer_stage,'--lifecycle','--json').stdout)
            assert peer_status['state']=='running', peer_status
        finally:
            cli('kill',peer_stage,'--json')
            peer.communicate(timeout=60)
            dropped=discard(peer_stage,review(peer_stage))
            assert dropped.returncode==0, (dropped.stdout,dropped.stderr)
    elif mode=='pty':
        pid,master=pty.fork()
        if pid==0:
            os.chdir(project); before=termios.tcgetattr(0)
            args=[binary,'exec','-it',str(stage),'sh','-c',
                'test -t 0 && test -t 1 || exit 32; printf "TTY_READY\\n"; read value; stty size; printf "GOT:%s\\n" "$value"; exit 6']
            child=subprocess.Popen(args,env=env)
            try:
                code=child.wait(timeout=15)
                restored=termios.tcgetattr(0)==before
                print('RESTORED:%s CODE:%s'%(int(restored),code),flush=True)
                os._exit(0 if restored and code==6 else 33)
            except BaseException:
                child.kill(); child.wait(); os._exit(34)
        output=bytearray(); resized=None; sent=False; deadline=time.monotonic()+20
        try:
            while time.monotonic()<deadline:
                ready,_,_=select.select([master],[],[],.05)
                if ready:
                    try: chunk=os.read(master,4096)
                    except OSError: break
                    if not chunk: break
                    output.extend(chunk); assert len(output)<65536
                if b'TTY_READY' in output and resized is None:
                    fcntl.ioctl(master,termios.TIOCSWINSZ,struct.pack('HHHH',42,100,0,0))
                    resized=time.monotonic()
                if resized and not sent and time.monotonic()-resized>.15:
                    os.write(master,b'hello tty\n'); sent=True
                if b'RESTORED:' in output: break
            _,status=os.waitpid(pid,0)
            assert status==0 and b'GOT:hello tty' in output and b'42 100' in output, bytes(output)
            assert b'RESTORED:1 CODE:6' in output, bytes(output)
        except BaseException:
            try: os.kill(pid,signal.SIGKILL)
            except ProcessLookupError: pass
            raise
        finally: os.close(master)
        assert state()['state']=='running'
finally:
    # Owner allows 2s cancellation plus 45s receipt finalization; wait for it.
    killed=cli('kill',stage,'--json')
    out,err=run.communicate(timeout=60)
assert cli('exec',stage,'true').returncode!=0, 'stopped Session was implicitly restarted'
reviewed=review(stage)
if mode=='ordinary':
    assert 'filesystem' in reviewed, {'review':reviewed, 'kill':(killed.returncode,killed.stdout,killed.stderr), 'owner':(run.returncode,out,err)}
    assert any(x['path']=='child.txt' for x in reviewed['filesystem']['changes']), reviewed
if mode!='overlap':
    dropped=discard(stage,reviewed)
    assert dropped.returncode==0, (dropped.stdout,dropped.stderr,killed.stdout,killed.stderr,out,err,state())
"#;

fn run(mode: &str) {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new("python3")
        .args(["-c", CASE, env!("CARGO_BIN_EXE_pvisor")])
        .arg(root.path())
        .arg(mode)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn same_session_exec_shares_policy_and_cleans_only_its_own_processes() {
    run("ordinary");
}

#[test]
fn session_exec_pty_handles_input_resize_exit_and_terminal_restore() {
    run("pty");
}

#[test]
fn another_live_sandbox_cannot_pin_this_sessions_fuse_teardown() {
    run("overlap");
}

#[test]
fn named_host_container_shares_one_execution_across_cli_commands() {
    let root = tempfile::tempdir().unwrap();
    let output = Command::new("python3")
        .args(["-c", r#"
import json, os, pathlib, subprocess, sys, time
binary, root = sys.argv[1], pathlib.Path(sys.argv[2])
work = root/'work'
work.mkdir()
env = dict(PATH=os.environ['PATH'], HOME=str(root), PVISOR_RUN_HOME=str(root/'runs'),
           PVISOR_DOCKER_HOME=str(root/'docker'))
def cli(*args, ok=True):
    p = subprocess.run([binary,*args],cwd=work,env=env,capture_output=True,text=True,timeout=10)
    assert (p.returncode == 0) == ok, (args,p.stdout,p.stderr)
    return p.stdout.strip() if ok else p.stderr
owner = subprocess.Popen([binary,'run','--name','coding','--network','none','@host',
    'sh','-c','trap "echo signalled > result" USR1; trap "exit 7" TERM; echo started; while :; do sleep .1; done'],
    cwd=work, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
try:
    deadline = time.monotonic()+15
    while not (short := cli('ps','-q','--filter','name=coding')):
        assert owner.poll() is None, owner.communicate()
        assert time.monotonic()<deadline, 'missing running container'
        time.sleep(.05)
    row = json.loads(cli('container','inspect',short))[0]
    assert row['Id'].startswith(short) and row['Name']=='/coding'
    assert row['Config']['Image']=='@host' and row['Pvisor']['Executor']=='host'
    assert row['Id']==json.loads(cli('status','last','--lifecycle','--json'))['run']['run_id']
    conflict = cli('run','--name','coding','--network','none','@host','true',ok=False)
    assert 'already in use: coding (running)' in conflict and 'pvisor ps -a' in conflict, conflict
    assert 'launch request' not in conflict and 'pvisor review' not in conflict, conflict
    while cli('logs','coding')!='started':
        assert time.monotonic()<deadline, 'missing live stdout'
        time.sleep(.05)
    assert cli('kill','-s','USR1','coding')=='coding'
    assert cli('container','exec','coding','sh','-c','while ! test -s result; do sleep .05; done; cat result')=='signalled'
    assert not (work/'result').exists()
    assert cli('container','stop','-t','3',short)==short
    assert cli('wait','coding')=='7'
    assert owner.wait(timeout=10)==7
    assert not cli('ps','-q')
    assert cli('ps','-a','--filter','exited=7','--format','{{.Names}} {{.Image}}')=='coding @host'
    assert cli('inspect','--format','{{.State.ExitCode}}','coding')=='7'
    assert cli('logs','coding')=='started'
    assert '+signalled' in cli('review','coding','--diff')
    def terminal(*args):
        master, slave = os.openpty()
        try:
            p = subprocess.run([binary,*args],cwd=work,env=env,stdin=slave,stdout=slave,
                               stderr=subprocess.PIPE,timeout=10)
            assert p.returncode == 0, p.stderr
            import select
            data = b''
            while select.select([master],[],[],0)[0]:
                data += os.read(master,4096)
            return data.decode()
        finally:
            os.close(master)
            os.close(slave)
    listing = terminal('ps','-a')
    assert 'CHANGES' in listing and 'staged' in listing, listing
    assert 'CHANGES' not in cli('ps','-a')
    assert cli('ps','-a','--format','{{.Changes}}') == 'staged'
    assert terminal('ps','-aq').strip() == short
    review = terminal('review','coding','--diff')
    for line in ['pvisor apply coding --interactive','pvisor drop -i coding','pvisor export coding']:
        assert line in review, review
    assert '--reviewed' not in review and str(root/'runs') not in review, review
    assert '--reviewed' in terminal('review','coding','--details')
    conflict = cli('run','--name','coding','@host','true',ok=False)
    assert 'pvisor review coding --files' in conflict and 'launch request' not in conflict, conflict
    refused = cli('cp',f'coding:{work}/result','../copied',ok=False)
    assert 'pvisor export coding --path=result -o ../build-results' in refused, refused
    assert not (root/'copied').exists()
    exported = cli('export','coding','--path=result','-o','../build-results')
    assert 'pvisor rm -i coding' in exported, exported
    assert (root/'build-results/files/result').read_text().strip() == 'signalled'
    refused = cli('rm','-f','coding',ok=False)
    assert 'unaccepted' in refused and 'pvisor drop -i coding' in refused and 'pvisor apply coding' in refused, refused
    assert 'pvisor rm coding' in refused and 'pvisor review coding --diff' in refused, refused
    assert 'pvisor rm -i coding' in refused, refused
    assert 'terminal' in cli('rm','-i','coding',ok=False)
    (work/'coding').write_text('unrelated')
    refused = cli('rm','coding',ok=False)
    assert f"pvisor review {row['Id']} --diff" in refused and 'pvisor drop -i coding' not in refused, refused
    assert (work/'coding').read_text() == 'unrelated'
    (work/'coding').unlink()
    assert 'drop --reviewed' in cli('drop','coding',ok=False)
    reviewed = json.loads(cli('review','coding','--json'))
    assert reviewed['run']['run_id'] == row['Id']
    assert 'pvisor rm coding' in cli('drop','coding','--reviewed',reviewed['review_context']['review_id'])
    assert 'dropped' in terminal('ps','-a')
    cli('rm','coding')
    assert not cli('ps','-aq')
    cli('run','--name','coding','@host','sh','-c','echo temporary > scratch')
    import select
    for answer, expected in [(b'\n',130),(b'y\n',0)]:
        master, slave = os.openpty()
        child = subprocess.Popen([binary,'rm','-i','coding'], cwd=work, env=env,
                                 stdin=slave,stdout=slave,stderr=slave)
        try:
            data = b''
            deadline = time.monotonic()+10
            while b'[y/N]' not in data:
                assert time.monotonic()<deadline and len(data)<65536, data
                if select.select([master],[],[],0.1)[0]:
                    data += os.read(master,4096)
                else:
                    assert child.poll() is None, data
            assert b'coding' in data and b'Added scratch' in data and b'release' in data, data
            os.write(master,answer)
            assert child.wait(timeout=8)==expected, data
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)
            os.close(master)
            os.close(slave)
        if expected == 130:
            assert 'Added scratch' in cli('review','coding','--files')
    assert not cli('ps','-aq') and not (work/'scratch').exists()
    assert (root/'build-results/files/result').read_text().strip()=='signalled'
    cli('run','--name','coding','@host','true')
    cli('rm','coding')
finally:
    if owner.poll() is None:
        owner.terminate()
        try: owner.wait(timeout=5)
        except subprocess.TimeoutExpired: owner.kill(); owner.wait()
"#, env!("CARGO_BIN_EXE_pvisor")])
        .arg(root.path())
        .output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
