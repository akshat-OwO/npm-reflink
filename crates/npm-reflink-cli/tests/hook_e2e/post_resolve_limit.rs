use super::*;

const SCRIPT: &str = r#"
const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { runPostResolve } = require(process.argv[1]);

const TIMEOUT = 300;
const KEYS = '{"nodes":{}}';

const run = async ({ replyAfter, answers }) => {
  const child = new EventEmitter();
  child.stdout = Object.assign(new EventEmitter(), { setEncoding() {} });
  child.kill = () => child.emit('close', null, 'SIGTERM');
  const print = (line) => child.stdout.emit('data', `${JSON.stringify(line)}\n`);
  const written = [];
  const receive = (text) => {
    written.push(text);
    if (text === `${KEYS}\n` && answers) {
      print({ notice: 'publishing' });
    }
  };
  child.stdin = Object.assign(new EventEmitter(), {
    write: receive,
    end(text) {
      if (text) {
        receive(text);
        print({ status: 'done' });
        child.emit('close', 0, null);
      } else {
        child.emit('close', 1, null);
      }
    },
    destroy() {},
  });
  const git = {
    asks: (question) => question.status === 'git_probe',
    reply: () =>
      new Promise((resolve) => setTimeout(resolve, replyAfter, { keys: JSON.parse(KEYS) })),
  };
  const x = {
    postResolve: { args: ['fast-path'], timeout: TIMEOUT, cwd: '/p' },
    spawn: (bin, args) => {
      assert.ok(args.includes('--git-session'));
      setImmediate(print, { status: 'git_probe' });
      return child;
    },
    bin: 'npm-reflink',
    path: require('node:path'),
    fs: require('node:fs'),
    resolvePrefetched: new Set(),
  };
  return { answer: await runPostResolve(x, {}, 'lock', new Map(), git), written };
};

(async () => {
  const slow = await run({ replyAfter: TIMEOUT * 2, answers: true });
  assert.deepEqual(slow.answer, { result: { status: 'done' } }, 'a slow host');
  assert.equal(slow.written.at(-1), '{"publish":true}\n', 'a slow host');

  const stuck = await run({ replyAfter: 0, answers: false });
  assert.match(stuck.answer.error, /timed out/, 'a run that hangs after the reply');
})().catch((err) => {
  console.error(err);
  process.exit(1);
});
"#;

#[test]
fn waiting_for_a_git_host_does_not_use_up_the_time_limit() {
    let out = Command::new("node")
        .args(["-e", SCRIPT])
        .arg(hook_bundle_path())
        .env_remove("NODE_OPTIONS")
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        stderr_str(&out),
    );
}
