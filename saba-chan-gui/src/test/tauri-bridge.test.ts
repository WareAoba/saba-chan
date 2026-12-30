/**
 * Tauri 브리지: window.__TAURI__ 위에 window.api를 만든다.
 * 데몬 요청은 daemon_request 명령으로, 네이티브 작업은 Rust 명령으로 간다.
 */
import { act, render } from '@testing-library/react';
import { createElement } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { installTauriBridge } from '../api/install';
import { setRemotePathPicker } from '../api/remotePathPicker';
import { DaemonEvents } from '../components/shell/DaemonEvents';
import { required } from './assertions';
import { setupServerStore } from './serverStore';

// biome-ignore lint/suspicious/noExplicitAny: 가짜 __TAURI__ 응답·요청 인자는 명령마다 모양이 달라 느슨하게 둔다
type Loose = any;

/**
 * 가짜 __TAURI__: invoke 응답은 handlers[명령](인자)로, listen은 emit으로 흉내 낸다.
 * 셸 Tauri 2처럼 리스너마다 대상이 있다: 전역 event.listen은 기본이 Any(모든 창에 보낸 것을 받는다),
 * 창의 listen은 그 창 이름. emitTo(창)는 대상이 Any이거나 그 창인 리스너에 간다 (`app.emit_to`)
 */
function fakeTauri(handlers: Record<string, Loose> = {}) {
    const listeners = new Map<string, Set<{ cb: Loose; label: string | null }>>();
    const invoke = vi.fn(async (cmd: string, args?: Loose) => {
        const h = handlers[cmd];
        return typeof h === 'function' ? h(args) : h;
    });
    const listen = vi.fn(async (name: string, cb: Loose, options?: Loose) => {
        let subs = listeners.get(name);
        if (!subs) {
            subs = new Set();
            listeners.set(name, subs);
        }
        const t = options?.target;
        const entry = { cb, label: typeof t === 'string' ? t : (t?.label ?? null) };
        subs.add(entry);
        return () => subs.delete(entry);
    });
    const emitTo = (label: string | null, name: string, payload: Loose) => {
        for (const { cb, label: l } of [...(listeners.get(name) || [])]) {
            if (label === null || l === null || l === label) cb({ event: name, payload });
        }
    };
    const emit = (name: string, payload: Loose) => emitTo('main', name, payload);
    const webviewWindow = {
        getCurrentWebviewWindow: () => ({
            label: 'main',
            listen: (name: string, cb: Loose) => listen(name, cb, { target: { kind: 'WebviewWindow', label: 'main' } }),
        }),
    };
    return { core: { invoke }, event: { listen }, webviewWindow, invoke, emit, emitTo };
}

/** daemon_request 응답을 경로별로 정한다 */
const daemon = (routes: Record<string, Loose>) => (args: Loose) => {
    const r = routes[`${args.method.toUpperCase()} ${args.path}`];
    if (!r) throw new Error(`unexpected request ${args.method} ${args.path}`);
    return typeof r === 'function' ? r(args) : r;
};

async function install(handlers: Record<string, Loose>) {
    const tauri = fakeTauri(handlers);
    const target: Loose = { __TAURI__: tauri, location: { search: '' } };
    await installTauriBridge(target);
    return { tauri, target, api: target.api };
}

const flush = () => new Promise((r) => setTimeout(r, 0));

describe('Tauri 브리지 설치', () => {
    it('__TAURI__가 있고 api가 없을 때만 설치한다', async () => {
        const plain: Loose = { location: { search: '' } };
        expect(await installTauriBridge(plain)).toBe(false);
        expect(plain.api).toBeUndefined();

        const existing: Loose = {};
        const withApi: Loose = { __TAURI__: fakeTauri(), api: existing, location: { search: '' } };
        expect(await installTauriBridge(withApi)).toBe(false);
        expect(withApi.api).toBe(existing);

        const { tauri, target } = await install({});
        expect(typeof target.api.serverList).toBe('function');
        expect(typeof target.api.shellOpenExternal).toBe('function');
        // 리스너를 단 뒤에 app_ready
        expect(tauri.invoke).toHaveBeenLastCalledWith('app_ready', undefined);
    });

    it('콘솔 팝아웃 창도 자기 창에 온 콘솔 스트림을 받는다 (초기화 이벤트는 받지 않는다)', async () => {
        const tauri = fakeTauri({ daemon_stream_open: { status: 200 } });
        const target: Loose = { __TAURI__: tauri, location: { search: '?console-popout=a' } };
        await installTauriBridge(target);
        expect(tauri.invoke).not.toHaveBeenCalledWith('app_ready', undefined);
        const got: unknown[] = [];
        const close = await target.api.daemonConsoleStream({}, (b: unknown) => got.push(b), () => {});
        expect(typeof close).toBe('function');
        const { id } = required(tauri.invoke.mock.calls.find((c: Loose[]) => c[0] === 'daemon_stream_open'))[1];
        tauri.emit('daemon:stream', { id, event: 'message', data: { lines: [] } });
        expect(got).toEqual([{ lines: [] }]);
    });

    it('콘솔 팝아웃 창은 이벤트 스트림을 받지 않으므로 받는 것으로 보지 않는다 (목록을 사용자 주기로 읽게)', async () => {
        const tauri = fakeTauri();
        const target: Loose = { __TAURI__: tauri, location: { search: '?console-popout=a' } };
        await installTauriBridge(target);
        expect(target.api.daemonEventsLive()).toBe(false);
        // 메인 창은 셸이 끊김을 알리기 전까지 받는 것으로 본다
        const { api } = await install({});
        expect(api.daemonEventsLive()).toBe(true);
    });

    it('바탕화면 펫 창은 자기 이벤트만 받고 초기화(app_ready)를 부르지 않는다', async () => {
        const tauri = fakeTauri();
        const target: Loose = { __TAURI__: tauri, location: { search: '?desktop-overlay=1&scale=100' } };
        await installTauriBridge(target);
        expect(tauri.invoke).not.toHaveBeenCalledWith('app_ready', undefined);
        const got: unknown[] = [];
        target.api.onOverlayScale((s: unknown) => got.push(s));
        target.api.onDaemonEvent((e: unknown) => got.push(e));
        tauri.emit('overlay:scale', 120);
        tauri.emit('events:message', { type: 'x' });
        expect(got).toEqual([120, { type: 'x' }]);
    });
});

describe('데몬 응답 가공', () => {
    // 에이전트 상태는 데몬이 정한 `state`를 그대로 쓴다 (오류 코드를 다시 해석하지 않는다)
    it('디스코드 에이전트 상태는 데몬의 state를 따른다', async () => {
        const { api } = await install({
            daemon_request: daemon({ 'GET /api/relay/agent': { status: 200, data: { state: 'replaced', running: false, lastErrorCode: 'something_new' } } }),
        });
        expect(await api.discordBotStatus()).toMatchObject({ status: 'replaced', running: false });
    });

    it('bot-config를 못 읽으면 기본값을 꾸며 내지 않고 실패한다 (저장이 디스크 값을 덮지 않게)', async () => {
        const { api } = await install({
            daemon_request: daemon({ 'GET /api/config/bot': { status: 0, error: 'timeout', code: 'ETIMEDOUT' } }),
        });
        await expect(api.botConfigLoad()).rejects.toThrow();
    });

    it('릴레이 노드·멤버 목록이 실패하면 빈 배열 대신 오류를 돌려준다', async () => {
        const { api } = await install({
            daemon_request: daemon({
                'GET /api/relay/host/h1/nodes': { status: 401, data: { error: 'unauthorized' } },
                'GET /api/relay/node/g1/members?withStatus=1': { status: 0, error: 'timeout', code: 'ETIMEDOUT' },
                'GET /api/permissions/g1/import': { status: 502, data: { error: 'relay_error' } },
            }),
        });
        expect(await api.relayListHostNodes('h1')).toMatchObject({ error: 'unauthorized' });
        expect(await api.relayListNodeMembers('g1')).toMatchObject({ error: expect.any(String) });
        expect(await api.permissionsImportCandidates('g1')).toMatchObject({ error: 'relay_error' });
    });

    it('GUI 설정 저장은 부른 순서대로 한다 (앞 저장이 늦게 끝나 뒤 저장을 덮지 않게)', async () => {
        let releaseFirst: (() => void) | undefined;
        const puts: Loose[] = [];
        const { api } = await install({
            daemon_request: daemon({
                'PATCH /api/config/gui': (args: Loose) => {
                    puts.push(args.body.theme);
                    if (puts.length === 1)
                        return new Promise((r) => (releaseFirst = () => r({ status: 200, data: { success: true } })));
                    return { status: 200, data: { success: true } };
                },
            }),
        });
        const first = api.settingsSave({ theme: 'old' });
        const second = api.settingsSave({ theme: 'new' });
        await flush();
        expect(puts).toEqual(['old']);
        required(releaseFirst)();
        await Promise.all([first, second]);
        expect(puts).toEqual(['old', 'new']);
    });

    // 데몬이 잠근 채 합친다. GET으로 읽어 통째로 보내면 그 사이 CLI가 바꾼 값을 되돌린다
    it('데몬이 응답하면 바꾼 키만 PATCH하고 미리 읽지 않는다', async () => {
        const bodies: Loose[] = [];
        const get = vi.fn(() => ({ status: 200, data: { theme: 'light', language: 'en' } }));
        const { api } = await install({
            daemon_request: daemon({
                'GET /api/config/gui': get,
                'PATCH /api/config/gui': (args: Loose) => {
                    bodies.push(args.body);
                    return { status: 200, data: { success: true } };
                },
            }),
        });
        expect(await api.settingsSave({ theme: 'dark' })).toBe(true);
        expect(bodies).toEqual([{ theme: 'dark' }]);
        expect(get).not.toHaveBeenCalled();
    });

    // 셸이 저장 직전 상태에 합친다. 여기서 미리 읽어 합치면 그 사이 셸이 바꾼 값(창 위치 등)을 되돌린다
    it('데몬이 응답하지 않으면 바꾼 키만 셸 로컬 저장에 넘긴다', async () => {
        let saved: unknown;
        const { api } = await install({
            daemon_request: daemon({
                'PATCH /api/config/gui': { status: 0, error: 'connect refused', code: 'ECONNREFUSED' },
            }),
            settings_local_load: () => {
                throw new Error('미리 읽지 않는다');
            },
            settings_local_save: (args: Loose) => {
                saved = args.settings;
                return true;
            },
        });
        expect(await api.settingsSave({ theme: 'dark' })).toBe(true);
        expect(saved).toEqual({ theme: 'dark' });
    });

    it('IPC 포트를 저장해도 지금 데몬과의 연결 주소는 바꾸지 않는다 (데몬은 다시 켤 때 새 포트를 쓴다)', async () => {
        const { api, tauri } = await install({
            daemon_request: daemon({
                'PATCH /api/config/gui': { status: 200, data: { success: true } },
            }),
        });
        expect(await api.settingsSave({ ipcPort: 57475 })).toBe(true);
        expect(tauri.invoke.mock.calls.map((c) => c[0])).not.toContain('refresh_ipc_base');
    });

    it('경로에 넣는 이름은 인코딩한다 (공백·빗금이 든 서버 이름)', async () => {
        const { api } = await install({
            daemon_request: daemon({
                'GET /api/instance/My%20Server/status': { status: 200, data: { status: 'running' } },
                'POST /api/instance/a%2Fb/stop': { status: 200, data: { success: true } },
            }),
        });
        expect(await api.instanceStatus('My Server')).toEqual({ status: 'running' });
        expect(await api.instanceStop('a/b')).toEqual({ success: true });
    });

    it('서버가 없다는 404는 서버 없음으로 돌려준다', async () => {
        const { api } = await install({
            daemon_request: daemon({
                'GET /api/instance/gone/status': { status: 404, data: { error_code: 'instance_not_found' } },
            }),
        });
        expect((await api.instanceStatus('gone', 'Gone')).error).toBeTruthy();
    });

    it('instanceStart는 404를 서버 없음 문구로, 409는 데몬 문구를 살려 넘긴다', async () => {
        const { api } = await install({
            daemon_request: daemon({
                'POST /api/instance/x/start': { status: 404, data: { error_code: 'not_found' } },
                'POST /api/instance/y/start': {
                    status: 409,
                    data: { error_message: '포트 사용 중', error_code: 'port' },
                },
                'POST /api/instance/z/start': { status: 409, data: {} },
            }),
        });
        const missing = await api.instanceStart('x');
        expect(missing.error_code).toBe('not_found');
        expect(missing.error).toContain('x');
        expect(missing.error).not.toBe('Request failed with status code 404');

        expect(await api.instanceStart('y')).toEqual({
            error_message: '포트 사용 중',
            error_code: 'port',
            error: '포트 사용 중',
        });
        expect((await api.instanceStart('z')).error).toContain('z');
    });

    it('instanceStart는 데몬이 켜기 전에 거절한 422(익스텐션·의존성·지원 OS)를 200으로 오던 본문 그대로 넘긴다', async () => {
        const refused = {
            success: false,
            error: "Module 'pal' runs on windows only, not linux",
            error_code: 'module_platform_unsupported',
            module: 'pal',
        };
        const { api } = await install({
            daemon_request: daemon({
                'POST /api/instance/old/start': { status: 200, data: refused },
                'POST /api/instance/new/start': { status: 422, data: refused },
            }),
        });
        expect(await api.instanceStart('new')).toEqual(await api.instanceStart('old'));
    });

    it('executeCommand는 명령을 다듬고 빈 args는 null로 보낸다', async () => {
        const seen: Loose[] = [];
        const { api } = await install({
            daemon_request: (args: Loose) => {
                seen.push(args);
                return { status: 200, data: { success: true } };
            },
        });
        await api.executeCommand('i1', { command: '  say hi  ', args: {} });
        await api.executeCommand('i1', { command: 'kick', args: { player: 'p' } });
        expect(seen[0]).toMatchObject({
            method: 'POST',
            path: '/api/instance/i1/command',
            body: { command: 'say hi', args: null },
            timeoutMs: 30000,
        });
        expect(seen[1].body).toEqual({ command: 'kick', args: { player: 'p' } });
    });

    it('명시한 입력 방식을 보내고 422 거절의 사유와 결과를 전달한다', async () => {
        const seen: Loose[] = [];
        const rejection = {
            success: false,
            error_code: 'command_failed',
            rejected: { reason: 'Offline' },
            outcome: 'rejected',
        };
        const { api } = await install({
            daemon_request: (args: Loose) => {
                seen.push(args);
                return { status: 422, data: rejection };
            },
        });
        const res = await api.executeCommand('i1', { command: 'say hi', mode: 'console' });
        await api.instanceCommands('i1', true);
        expect(seen[0].body).toEqual({ command: 'say hi', mode: 'console', args: null });
        expect(res).toMatchObject(rejection);
        expect(seen[1].path).toBe('/api/instance/i1/commands?refresh=true');
    });

    it('instanceDelete는 데몬이 정지 대기·훅·폴더 삭제를 마칠 때까지 기다린다 (기본 5초로 끊지 않는다)', async () => {
        const seen: Loose[] = [];
        const { api } = await install({
            daemon_request: (args: Loose) => {
                seen.push(args);
                return { status: 200, data: { success: true } };
            },
        });
        await api.instanceDelete('i1');
        expect(seen[0]).toMatchObject({ method: 'DELETE', path: '/api/instance/i1' });
        expect(seen[0].timeoutMs).toBeGreaterThanOrEqual(60000);
        await api.instanceDelete('i1', { keepSettings: true });
        expect(seen[1]).toMatchObject({ method: 'DELETE', path: '/api/instance/i1?keep_settings=true' });
    });

    it('격리 해제·확장 GUI 허락은 셸 명령(네이티브 확인 창)으로만 기록하고, 철회는 데몬에 바로 보낸다', async () => {
        const seen: Loose[] = [];
        const { api, tauri } = await install({
            sandbox_consent_allow: ({ kind }: Loose) => ({ success: true, kind }),
            daemon_request: (args: Loose) => {
                seen.push(args);
                return { status: 200, data: { success: true } };
            },
        });
        expect(await api.sandboxAllowUnisolated('module-x')).toEqual({ success: true, kind: 'unisolated' });
        await api.sandboxAllowExtensionGui('ext-y');
        expect(tauri.invoke).toHaveBeenCalledWith('sandbox_consent_allow', {
            kind: 'unisolated',
            component: 'module-x',
        });
        expect(tauri.invoke).toHaveBeenCalledWith('sandbox_consent_allow', {
            kind: 'extension-gui',
            component: 'ext-y',
        });
        expect(seen).toEqual([]);
        await api.sandboxRevokeExtensionGui('ext-y');
        await api.sandboxListExtensionGui();
        // GUI 동의는 번들을 주는 이 PC 데몬의 것: 원격 데몬을 고른 동안에도 이 PC에서 보고 철회한다
        expect(seen[0]).toMatchObject({ method: 'DELETE', path: '/api/sandbox/extension-gui/ext-y', target: 'local' });
        expect(seen[1]).toMatchObject({ method: 'GET', path: '/api/sandbox/extension-gui', target: 'local' });
    });

    it('instanceDelete가 시간 안에 답을 못 받으면 error_code ETIMEDOUT을 함께 돌려준다', async () => {
        const { api } = await install({
            daemon_request: () => ({ status: 0, error: 'operation timed out', code: 'ETIMEDOUT' }),
        });
        expect((await api.instanceDelete('i1')).error_code).toBe('ETIMEDOUT');
    });

    it('managedStdin이 답을 못 받으면(연결 오류) error_code를 함께 돌려준다', async () => {
        const { api } = await install({
            daemon_request: () => ({ status: 0, error: 'operation timed out', code: 'ETIMEDOUT' }),
        });
        expect(await api.managedStdin('i1', 'list')).toMatchObject({ error_code: 'ETIMEDOUT' });
    });

    it('executeCommand는 HTTP 오류에서 데몬 문구와 error_code·field를 넘긴다', async () => {
        const { api } = await install({
            daemon_request: () => ({
                status: 400,
                data: { error_message: '플레이어 이름이 필요해요', error_code: 'missing_arg', field: 'player' },
            }),
        });
        expect(await api.executeCommand('i1', { command: 'kick' })).toEqual({
            error: '플레이어 이름이 필요해요',
            error_code: 'missing_arg',
            field: 'player',
        });
    });
});

describe('원격 데몬 (G1)', () => {
    it('원격 데몬에 짝을 맺고, 다룰 데몬은 셸 명령으로 고른다', async () => {
        const { api, tauri } = await install({
            daemon_request: daemon({
                'POST /api/remote/daemons': (args: Loose) => ({ status: 200, data: { hostId: args.body.hostId, name: '게임 PC' } }),
            }),
            daemon_target_set: (args: Loose) => ({ success: true, target: args.target }),
        });
        expect(await api.remoteConnect('host-b')).toEqual({ hostId: 'host-b', name: '게임 PC' });
        expect(await api.daemonTargetSet('')).toEqual({ success: true, target: null });
        expect(tauri.invoke).toHaveBeenCalledWith('daemon_target_set', { target: null });
    });

    it('원격 데몬을 다루는 중에는 이 PC의 대화상자 대신 그 데몬의 폴더에서 고른다 (D2)', async () => {
        let target = 'host-b';
        const asked: Loose[] = [];
        setRemotePathPicker(async (req) => {
            asked.push(req);
            return req.kind === 'folder' ? '/srv/game' : req.kind === 'save' ? '/srv/out.zip' : '/srv/game/server.jar';
        });
        const { api, tauri } = await install({
            daemon_target_get: () => ({ target }),
            dialog_open_folder: () => 'C:/local',
            dialog_open_file: () => 'C:/local/a.jar',
            daemon_request: daemon({ 'POST /api/migration/export': { status: 200, data: { success: true } } }),
        });
        expect(await api.openFolderDialog()).toBe('/srv/game');
        expect(await api.openFileDialog({ filters: [{ name: 'Jar', extensions: ['jar'] }] })).toBe('/srv/game/server.jar');
        expect(await api.dataExport({})).toEqual({ success: true });
        expect(tauri.invoke.mock.calls.some(([cmd]) => cmd.startsWith('dialog_'))).toBe(false);
        expect(asked[0]).toEqual({ kind: 'folder', extensions: null, defaultName: null });
        expect(asked[1]).toEqual({ kind: 'file', extensions: ['jar'], defaultName: null });
        expect(asked[2].kind).toBe('save');
        expect(asked[2].extensions).toEqual(['zip']);
        expect(asked[2].defaultName).toMatch(/^saba-chan-export-.*\.zip$/);
        const exported = tauri.invoke.mock.calls.find(([cmd, a]) => cmd === 'daemon_request' && a.path === '/api/migration/export');
        expect(required(exported)[1].body.path).toBe('/srv/out.zip');

        // 고르기 창이 없으면(띄우기 전) 이 PC 경로를 보내지 않고 그만둔다
        setRemotePathPicker(null);
        expect(await api.openFolderDialog()).toBeNull();

        target = null as never;
        expect(await api.openFolderDialog()).toBe('C:/local');
        expect(await api.openFileDialog({})).toBe('C:/local/a.jar');
    });

    it('원격 데몬 폴더 보기는 고른 데몬에 묻는다', async () => {
        const { api } = await install({
            daemon_request: daemon({
                'GET /api/system/browse?path=%2Fsrv&files=zip': { status: 200, data: { success: true, entries: [] } },
            }),
        });
        expect(await api.systemBrowse('/srv', ['zip'])).toEqual({ success: true, entries: [] });
    });

    it('합쳐 보기는 모든 데몬의 서버를 이 PC에 묻고, 서버 하나는 그 데몬에 바로 켜고 끈다', async () => {
        const calls: Loose[] = [];
        const { api } = await install({
            daemon_request: (args: Loose) => {
                calls.push(args);
                if (args.path === '/api/remote/servers') return { status: 200, data: { daemons: [] } };
                return { status: 200, data: { success: true } };
            },
        });
        expect(await api.remoteServers()).toEqual({ daemons: [] });
        expect(calls[0].target).toBeUndefined();
        expect(await api.remoteInstanceAction('host-b', 'id 1', 'start')).toEqual({ success: true });
        expect(await api.remoteInstanceAction(null, 'id-2', 'stop')).toEqual({ success: true });
        expect(calls[1]).toMatchObject({ method: 'POST', path: '/api/instance/id%201/start', target: 'host-b' });
        expect(calls[2]).toMatchObject({ method: 'POST', path: '/api/instance/id-2/stop', target: 'local', body: {} });
        expect(await api.remoteInstanceAction('host-b', 'x', 'delete')).toMatchObject({ success: false });
        expect(calls).toHaveLength(3);
        // 약관 동의도 그 데몬에 보낸다
        await api.remoteInstanceAgreements('host-b', 'id 1', ['eula']);
        expect(calls[3]).toMatchObject({ method: 'POST', path: '/api/instance/id%201/agreements', target: 'host-b', body: { accept: ['eula'] } });
    });

    it('익스텐션 GUI 번들·스타일은 원격 데몬을 고른 동안에도 이 PC 데몬에서 받는다', async () => {
        const calls: Loose[] = [];
        const { api } = await install({
            daemon_target_get: { target: 'host-b' },
            daemon_request: (args: Loose) => {
                calls.push(args);
                return { status: 200, data: args.path.endsWith('/styles') ? '.a{}' : 'bundle()' };
            },
        });
        expect(await api.extensionGuiBundle('ext a')).toBe('bundle()');
        expect(await api.extensionGuiStyles('ext a')).toBe('.a{}');
        expect(calls[0]).toMatchObject({ method: 'GET', path: '/api/extensions/ext%20a/gui', target: 'local' });
        expect(calls[1]).toMatchObject({ method: 'GET', path: '/api/extensions/ext%20a/gui/styles', target: 'local' });
    });

    it('익스텐션 GUI 정적 파일은 이름의 조각마다 인코딩해 이 PC 데몬에서 base64로 받고, 없으면 null', async () => {
        const calls: Loose[] = [];
        const { api } = await install({
            daemon_target_get: { target: 'host-b' },
            daemon_request: (args: Loose) => {
                calls.push(args);
                return args.path.endsWith('missing.webp') ? { status: 404, data: '' } : { status: 200, data: 'UklGRg==' };
            },
        });
        expect(await api.extensionGuiAsset('ext a', 'sprites/idle me.webp')).toBe('UklGRg==');
        expect(calls[0]).toMatchObject({
            method: 'GET',
            path: '/api/extensions/ext%20a/gui/assets/sprites/idle%20me.webp',
            responseType: 'base64',
            target: 'local',
        });
        expect(await api.extensionGuiAsset('ext a', 'missing.webp')).toBeNull();
    });

    it('고른 원격 데몬에 닿지 못한 오류는 어느 화면에서든 문구로 온다', async () => {
        const { api } = await install({
            daemon_request: daemon({
                'POST /api/instance/a/stop': { status: 502, data: { error: 'remote_unreachable', error_code: 'remote_unreachable' } },
            }),
        });
        expect(await api.instanceStop('a')).toMatchObject({
            error_code: 'remote_unreachable',
            error: 'Remote daemon connection failed. Check that the PC is on and Saba-chan is running.',
        });
    });
});

describe('가져오기 (dataImport)', () => {
    it('파일 선택을 취소하면 {canceled:true}, 고르면 결과에 path를 붙인다', async () => {
        let picked: Loose = null;
        const requests: Loose[] = [];
        const { api } = await install({
            dialog_open_file: () => picked,
            daemon_request: (args: Loose) => {
                requests.push(args);
                return { status: 200, data: { success: true, preview: [] } };
            },
        });
        expect(await api.dataImport({ dryRun: true })).toEqual({ canceled: true });
        expect(requests).toHaveLength(0);

        picked = '/tmp/backup.zip';
        const result = await api.dataImport({ dryRun: true });
        expect(result).toEqual({ success: true, preview: [], path: '/tmp/backup.zip' });
        expect(requests[0]).toMatchObject({
            method: 'POST',
            path: '/api/migration/import',
            body: { path: '/tmp/backup.zip', dryRun: true, overwrite: false },
        });
    });
});

describe('이벤트', () => {
    it('셸이 번호 없는 resync를 보내면 자동 갱신을 꺼도 목록과 알림을 한 번 복구한다', async () => {
        const { api, tauri } = await install({});
        const previous = window.api;
        vi.useFakeTimers();
        try {
            const serverList = vi.fn().mockResolvedValue({ servers: [{ id: 's1', name: 'S', status: 'running' }] });
            const noticesList = vi.fn().mockResolvedValue({ success: true, notices: [] });
            window.api = { ...api, serverList, noticesList };
            const { result } = setupServerStore();
            const { unmount } = render(createElement(DaemonEvents, { onServersChanged: result.current.fetchServers }));
            tauri.emit('events:live', false);
            tauri.emit('events:live', false);
            await act(async () => vi.advanceTimersByTimeAsync(500));
            expect(serverList).not.toHaveBeenCalled();
            expect(noticesList).toHaveBeenCalledTimes(1);
            tauri.emit('events:live', true);
            tauri.emit('events:message', { type: 'resync', data: {} });
            await act(async () => vi.advanceTimersByTimeAsync(500));
            expect(serverList).toHaveBeenCalledTimes(1);
            expect(noticesList).toHaveBeenCalledTimes(2);
            expect(result.current.servers[0].name).toBe('S');
            unmount();
        } finally {
            window.api = previous;
            vi.useRealTimers();
        }
    });

    it('onDaemonEvent가 돌려준 함수로 그 구독만 해제한다', async () => {
        const { api, tauri } = await install({});
        const a = vi.fn();
        const b = vi.fn();
        const offA = api.onDaemonEvent(a);
        api.onDaemonEvent(b);
        tauri.emit('events:message', { id: 1, type: 'resync', data: {} });
        offA();
        tauri.emit('events:message', { id: 2, type: 'resync', data: {} });
        expect(a).toHaveBeenCalledTimes(1);
        expect(a).toHaveBeenCalledWith({ id: 1, type: 'resync', data: {} });
        expect(b).toHaveBeenCalledTimes(2);
    });

    it('바탕화면 오버레이 창에 보낸 이벤트는 메인 창에서 다시 받지 않는다 (알림이 두 번 뜨지 않게)', async () => {
        const { api, tauri } = await install({});
        const cb = vi.fn();
        api.onDaemonEvent(cb);
        // 셸은 데몬 이벤트 한 건을 메인 창과 오버레이 창에 하나씩 보낸다 (lifecycle.rs)
        const ev = { id: 7, type: 'instance.stopped', data: { instanceId: 'a' } };
        tauri.emitTo('main', 'events:message', ev);
        tauri.emitTo('desktop-overlay', 'events:message', ev);
        expect(cb).toHaveBeenCalledTimes(1);
    });

    it('늦게 구독한 onStatusUpdate도 마지막 상태를 바로 받는다', async () => {
        const { api, tauri } = await install({});
        tauri.emit('status:update', { step: 'daemon', message: 'd', ts: 1 });
        tauri.emit('status:update', { step: 'ready', message: 'r', ts: 2 });
        const cb = vi.fn();
        api.onStatusUpdate(cb);
        await flush();
        expect(cb).toHaveBeenCalledTimes(1);
        expect(cb).toHaveBeenCalledWith({ step: 'ready', message: 'r', ts: 2 });

        // 돌려받은 함수는 자기 구독만 뗀다: 다른 화면(알림 등)의 구독은 남는다
        const other = vi.fn();
        const off = api.onStatusUpdate(cb);
        api.onStatusUpdate(other);
        await flush();
        off();
        cb.mockClear();
        other.mockClear();
        tauri.emit('status:update', { step: 'ready', message: 'again', ts: 3 });
        expect(cb).not.toHaveBeenCalled();
        expect(other).toHaveBeenCalledTimes(1);
    });

    it('닫기 요청·콘솔 창 구독도 돌려준 함수로 그 구독만 해제한다', async () => {
        const { api, tauri } = await install({});
        const cases: [string, string, Loose][] = [
            ['onCloseRequest', 'app:closeRequest', undefined],
            ['onConsolePopoutOpened', 'console:popoutOpened', { instanceId: 'a' }],
            ['onConsolePopoutClosed', 'console:popoutClosed', { instanceId: 'a' }],
            ['onConsolePopinRequest', 'console:popinRequest', { instanceId: 'a', serverName: 'A' }],
        ];
        for (const [on, channel, payload] of cases) {
            const a = vi.fn();
            const b = vi.fn();
            const offA = api[on](a);
            api[on](b);
            offA();
            tauri.emit(channel, payload);
            expect(a, on).not.toHaveBeenCalled();
            expect(b, on).toHaveBeenCalledTimes(1);
        }
        expect(api.offStatusUpdate).toBeUndefined();
        expect(api.offCloseRequest).toBeUndefined();
    });

    it('closeResponse는 고른 값을 app_close_response로 넘긴다', async () => {
        const { api, tauri } = await install({});
        api.closeResponse('exit-interface');
        expect(tauri.invoke).toHaveBeenCalledWith('app_close_response', { choice: 'exit-interface' });
    });
});
