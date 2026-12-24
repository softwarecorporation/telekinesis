#![cfg(all(feature = "acp", unix))]

use std::process::{Command, Output};

// A real pipe peer: never send the next response until tk has replied.
const AGENT: &str = r#"
import json, os, signal, sys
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
turn = read()
assert turn['method'] == 'session/prompt' and turn['params']['sessionId'] == 's'
if mode == 'legacy':
    assert turn['params']['prompt'] == 'hello world'
    send(id=turn['id'], result=dict(content='legacy answer'))
    sys.exit()
assert turn['params']['prompt'] == [dict(type='text', text='hello world')]
if mode == 'error':
    send(id=turn['id'], error=dict(code=-32000, message='test failure'))
    sys.exit()
if mode == 'cancel':
    os.kill(os.getppid(), signal.SIGINT)
    assert read() == dict(jsonrpc='2.0', method='session/cancel', params=dict(sessionId='s'))
    print('received cancel', file=sys.stderr)
    sys.exit()
def chunk(text, sid='s', kind='agent_message_chunk'):
    update = dict(sessionUpdate=kind, content=dict(type='text', text=text))
    send(method='session/update', params=dict(sessionId=sid, update=update))
chunk('wrong session', 'other')
chunk('private', kind='agent_thought_chunk')
chunk('first ')
send(id='p', method='session/request_permission', params=dict(sessionId='s', options=[dict(kind='allow_once', optionId='yes', name='Yes')]))
assert read() == dict(jsonrpc='2.0', id='p', result=dict(outcome=dict(outcome='cancelled')))
send(id=turn['id'], method='fs/read_text_file', params={})
reply = read()
assert reply['id'] == turn['id'] and reply['error']['code'] == -32601
chunk('second')
send(id=turn['id'], result=dict(stopReason='end_turn', content='do not repeat'))
"#;

fn run(mode: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tk"))
        .args([
            "acp-client",
            "hello world",
            "--",
            "python3",
            "-c",
            AGENT,
            mode,
            "-v",
            "--version",
            "two words",
        ])
        .output()
        .unwrap()
}

#[test]
fn streams_only_agent_text_and_denies_client_requests() {
    let output = run("stream");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"first second");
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
fn interrupt_notifies_agent_and_exits_unsuccessfully() {
    let output = run("cancel");
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("received cancel"),
        "{output:?}"
    );
}
