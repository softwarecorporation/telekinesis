#![cfg(all(feature = "acp", unix))]

use std::io::Read;
use std::process::{Command, Output, Stdio};

// A real pipe peer: never send the next response until tk has replied.
const AGENT: &str = r#"
import json, os, signal, sys, time
signal.alarm(10)
mode = sys.argv[1]
assert sys.argv[2:] == ['-v', '--version', 'two words']
def read():
    msg = json.loads(input())
    assert msg['jsonrpc'] == '2.0'
    return msg
def send(**msg):
    print(json.dumps(dict(jsonrpc='2.0', **msg)), flush=True)
init = read()
assert init['method'] == 'initialize'
assert init['params']['protocolVersion'] == 1 and init['params']['clientCapabilities'] == {}
caps = {'serverInfo':{'name':'telekinesis'}} if mode == 'legacy' else {'agentCapabilities':{}}
send(id=init['id'], result=dict(protocolVersion=1, **caps))
new = read()
assert new['method'] == 'session/new'
assert new['params'] == dict(cwd=os.getcwd(), mcpServers=[])
send(id=new['id'], result=dict(sessionId='s'))
if mode == 'stalled-prompt':
    # Interrupt after the first byte, leaving the pipe full until cleanup starts.
    first = sys.stdin.read(1)
    os.kill(os.getppid(), signal.SIGINT)
    time.sleep(0.1)
    turn = json.loads(first + input())
    assert turn['method'] == 'session/prompt'
    assert turn['params']['prompt'] == [dict(type='text', text='x' * (120 * 1024))]
    assert read() == dict(jsonrpc='2.0', method='session/cancel', params=dict(sessionId='s'))
    print('cancel after prompt', file=sys.stderr, flush=True)
    sys.exit()
turn = read()
assert turn['method'] == 'session/prompt' and turn['params']['sessionId'] == 's'
if mode in ('-v', '--version'):
    assert turn['params']['prompt'] == [dict(type='text', text=mode)]
    send(id=turn['id'], result=dict(stopReason='end_turn'))
    sys.exit()
if mode == 'legacy':
    assert turn['params']['prompt'] == 'hello world'
    send(id=turn['id'], result=dict(content='legacy answer'))
    sys.exit()
assert turn['params']['prompt'] == [dict(type='text', text='hello world')]
if mode == 'partial':
    send(id=turn['id'], result=dict(content='partial'))
    sys.exit()
if mode == 'error':
    send(id=turn['id'], error=dict(code=-32000, message='test failure'))
    sys.exit()
if mode in ('cancel', 'stubborn'):
    # The inherited stderr pipe keeps output() waiting if the tool survives.
    if os.fork() == 0:
        time.sleep(2)
        print('tool survived', file=sys.stderr, flush=True)
        os._exit(0)
    os.kill(os.getppid(), signal.SIGINT)
    assert read() == dict(jsonrpc='2.0', method='session/cancel', params=dict(sessionId='s'))
    print('received cancel', file=sys.stderr, flush=True)
    if mode == 'stubborn':
        time.sleep(5)
    sys.exit()
def chunk(text, sid='s', kind='agent_message_chunk'):
    update = dict(sessionUpdate=kind, content=dict(type='text', text=text))
    send(method='session/update', params=dict(sessionId=sid, update=update))
if mode == 'backpressure':
    chunk('x' * (4 * 1024 * 1024))
    assert read() == dict(jsonrpc='2.0', method='session/cancel', params=dict(sessionId='s'))
    # Flush a final update before settling the cancelled turn.
    chunk('y' * (1024 * 1024))
    send(id=turn['id'], result=dict(stopReason='cancelled'))
    print('settled', file=sys.stderr, flush=True)
    sys.exit()
chunk('wrong session', 'other')
chunk('private', kind='agent_thought_chunk')
chunk('first ')
while not os.path.exists(os.environ['FIRST_CHUNK_ACK']):
    time.sleep(0.01)
send(id='p', method='session/request_permission', params=dict(sessionId='s', options=[dict(kind='allow_once', optionId='yes', name='Yes')]))
assert read() == dict(jsonrpc='2.0', id='p', result=dict(outcome=dict(outcome='cancelled')))
send(id=turn['id'], method='fs/read_text_file', params={})
reply = read()
assert reply['id'] == turn['id'] and reply['error']['code'] == -32601
chunk('second')
send(id=turn['id'], result=dict(stopReason='end_turn', content='do not repeat'))
"#;

fn client(mode: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tk"));
    let large_prompt;
    command.args([
        "acp-client",
        if mode.starts_with('-') {
            mode
        } else if mode == "stalled-prompt" {
            large_prompt = "x".repeat(120 * 1024);
            &large_prompt
        } else {
            "hello world"
        },
        "--",
        "python3",
        "-c",
        AGENT,
        mode,
        "-v",
        "--version",
        "two words",
    ]);
    command
}

fn run(mode: &str) -> Output {
    client(mode).output().unwrap()
}

#[test]
fn streams_only_agent_text_and_denies_client_requests() {
    let dir = tempfile::tempdir().unwrap();
    let ack = dir.path().join("first-chunk");
    let mut child = client("stream")
        .env("FIRST_CHUNK_ACK", &ack)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 6];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .unwrap();
    assert_eq!(&first, b"first ");
    std::fs::write(ack, []).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"second");
}

#[test]
fn modern_agent_content_without_stop_reason_is_not_a_completed_turn() {
    let output = run("partial");
    assert!(!output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing ACP stopReason"));
}

#[test]
fn supports_tk_server_string_prompt_and_final_content() {
    let output = run("legacy");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"legacy answer");
}

#[test]
fn reports_rpc_failure_on_stderr() {
    let output = run("error");
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("test failure"),
        "{output:?}"
    );
}

#[test]
fn interrupt_notifies_agent_and_stops_tools_even_if_agent_exits_first() {
    for mode in ["cancel", "stubborn"] {
        let output = run(mode);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(stderr.contains("received cancel"), "{mode}: {output:?}");
        assert!(!stderr.contains("tool survived"), "{mode}: {output:?}");
    }
}

#[test]
fn interrupt_while_agent_stalls_finishes_prompt_before_cancel() {
    let output = run("stalled-prompt");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("cancel after prompt"), "{output:?}");
    assert!(stderr.contains("ACP turn cancelled"), "{output:?}");
}

#[test]
fn interrupt_while_stdout_is_full_allows_agent_to_settle_and_exits() {
    use rustix::process::{kill_process, Pid, Signal};
    use std::time::{Duration, Instant};

    let mut child = client("backpressure")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdout.take().unwrap();
    pipe.read_exact(&mut [0]).unwrap();
    // Keep the reader open without draining the rest of the oversized chunk.
    kill_process(Pid::from_raw(child.id() as i32).unwrap(), Signal::INT).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("Ctrl+C hung behind stdout backpressure");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("settled"), "{output:?}");
    assert!(stderr.contains("ACP turn cancelled"), "{output:?}");
}

#[test]
fn version_flags_are_literal_prompts_after_acp_client() {
    for flag in ["-v", "--version"] {
        let output = run(flag);
        assert!(output.status.success(), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
    }
}
