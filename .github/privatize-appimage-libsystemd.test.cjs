const assert = require('node:assert/strict');
const { execFileSync, spawnSync } = require('node:child_process');
const { mkdirSync, mkdtempSync, rmSync, symlinkSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join } = require('node:path');
const { test } = require('node:test');

const script = join(__dirname, 'privatize-appimage-libsystemd.sh');

function compile(output, source, ...flags) {
  execFileSync('cc', ['-x', 'c', '-', '-o', output, ...flags], { input: source });
}

function probe(output, symbol, lib, ...flags) {
  compile(output, `int ${symbol}(void); int main(void) { return ${symbol}() != 42; }`,
    `-L${lib}`, '-l:libsystemd.so.0', ...flags);
}

for (const symlink of [false, true]) {
  test(`isolates a bundled libsystemd ${symlink ? 'SONAME symlink' : 'file'}`, { skip: process.platform !== 'linux' }, (t) => {
    const root = mkdtempSync(join(tmpdir(), 'appimage-systemd-'));
    t.after(() => rmSync(root, { recursive: true, force: true }));
    const appdir = join(root, 'App Dir');
    const lib = join(appdir, 'usr/lib');
    const bin = join(appdir, 'usr/bin');
    const host = join(root, 'host');
    for (const dir of [lib, bin, host]) mkdirSync(dir, { recursive: true });

    const soname = 'libsystemd.so.0';
    const filename = symlink ? `${soname}.1` : soname;
    const dso = ['-shared', '-fPIC', `-Wl,-soname,${soname}`];
    compile(join(lib, filename), 'int bundled_api(void) { return 42; }', ...dso);
    if (symlink) symlinkSync(filename, join(lib, soname));
    compile(join(host, soname), 'int host_api(void) { return 42; }', ...dso);

    const appProbe = join(bin, 'app-probe');
    const hostProbe = join(root, 'host-probe');
    probe(appProbe, 'bundled_api', lib, '-Wl,-rpath,$ORIGIN/../lib',
      ...(symlink ? ['-Wl,--disable-new-dtags'] : []));
    probe(hostProbe, 'host_api', host, `-Wl,-rpath,${host}`);
    const env = { ...process.env, LD_LIBRARY_PATH: lib, LD_PRELOAD: '' };
    const original = spawnSync(hostProbe, { env, encoding: 'utf8' });
    assert.notEqual(original.status, 0);
    assert.match(original.stderr, /undefined symbol: host_api/);

    execFileSync('bash', [script, appdir]);

    assert.equal(spawnSync(appProbe, { env }).status, 0, 'app still finds its bundled library');
    assert.equal(spawnSync(hostProbe, { env }).status, 0, 'host tool uses its own library');
  });
}
