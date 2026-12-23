/**
 * 개발용 가짜 window.api — Tauri 셸 없이 `npm run dev`로 브라우저에서 화면을 볼 때만 쓴다.
 * index.tsx에서 실제 브리지 다음, 번역 초기화 전에 읽는다.
 */
import type { SabaApi } from '../api/createApi';
import { mockStorage } from './mockStorage';

const preview = import.meta.env.DEV && !window.api;

const mockChannels = {
    chatbot: ['111'],
    music: null,
    notify: null,
    botAvailable: true,
    channels: [
        { id: '111', name: '잡담', category: '채팅' },
        { id: '112', name: '질문', category: '채팅' },
        { id: '221', name: '음악', category: '놀이' },
        { id: '222', name: '공지', category: '' },
    ],
};
interface MockChannel {
    id: string;
    name: string;
    category: string;
    topic: string | null;
    slowmode: number;
    locked: { until: string | null } | null;
    autoClear: number | null;
}
interface MockMute {
    userId: string;
    name: string;
    avatarUrl: string | null;
    forever: boolean;
    until: string;
}
const mockModeration: {
    botAvailable: boolean;
    can: Record<string, boolean>;
    channels: MockChannel[];
    mutes: MockMute[];
} = {
    botAvailable: true,
    can: { manageMessages: true, manageChannels: true, manageRoles: true, moderateMembers: true },
    channels: [
        {
            id: '111',
            name: '잡담',
            category: '채팅',
            topic: '아무 얘기나',
            slowmode: 10,
            locked: null,
            autoClear: 1440,
        },
        { id: '112', name: '질문', category: '채팅', topic: null, slowmode: 0, locked: null, autoClear: null },
        { id: '221', name: '음악', category: '놀이', topic: null, slowmode: 0, locked: null, autoClear: null },
        { id: '222', name: '공지', category: '', topic: null, slowmode: 0, locked: { until: null }, autoClear: null },
    ],
    mutes: [],
};
const now = () => Math.floor(Date.now() / 1000);

interface MockCommandField {
    name: string;
    label: string;
    method: string;
    risk?: string;
    inputs?: { name: string; type: string; required: boolean }[];
}
interface MockModule {
    name: string;
    game_name: string;
    display_name: string;
    version: string;
    trust: string;
    description: string;
    interaction_mode?: string;
    protocols?: { supported: string[]; default: string };
    agreements?: { id: string; label: string; url: string }[];
    commands: { fields: MockCommandField[] };
    settings: { fields: Record<string, unknown>[] };
}

const modules: MockModule[] = [
    {
        name: 'minecraft',
        game_name: 'Minecraft',
        display_name: 'Minecraft: Java Edition',
        version: '1.2.0',
        trust: 'verified',
        description: 'Minecraft Java 서버',
        interaction_mode: 'console',
        protocols: { supported: ['stdin'], default: 'stdin' },
        agreements: [{ id: 'eula', label: 'Minecraft EULA', url: 'https://aka.ms/MinecraftEULA' }],
        commands: {
            fields: [
                {
                    name: 'say',
                    label: '전체 메시지',
                    method: 'stdin',
                    inputs: [{ name: 'message', type: 'text', required: true }],
                },
                { name: 'list', label: '접속자 목록', method: 'stdin' },
                { name: 'save-all', label: '월드 저장', method: 'stdin' },
                { name: 'stop', label: '서버 정지', method: 'stdin', risk: 'danger' },
            ],
        },
        settings: { fields: [{ name: 'port', label: '포트', type: 'number', default: 25565 }] },
    },
    {
        name: 'palworld',
        game_name: 'Palworld',
        display_name: 'Palworld',
        version: '1.0.0',
        trust: 'modified',
        description: 'Palworld 전용 서버',
        commands: { fields: [{ name: 'players', label: '접속자', method: 'rest' }] },
        settings: {
            fields: [{ name: 'port', label: '포트', type: 'number', field_type: 'number', default: 8211 }],
        },
    },
    {
        name: 'zomboid',
        game_name: 'Project Zomboid',
        display_name: 'Project Zomboid',
        version: '1.0.0',
        trust: 'unverified',
        description: 'Project Zomboid 서버',
        commands: { fields: [] },
        settings: { fields: [] },
    },
];

let servers: Record<string, unknown>[] = preview ? [
    {
        id: 'srv-1',
        name: '야생 서버',
        module: 'minecraft',
        status: 'running',
        start_time: now() - 3 * 3600 - 420,
        port: 25565,
        pid: 1234,
        server_version: '1.21.1',
        module_settings: { port: 25565 },
        players: { online: 3, max: 20 },
        // 데몬이 판정한 익스텐션 데이터 slot
        slots: {
            'ServerCard.badge': [{ extension: 'backup', text: '💾' }],
            'ServerDetail.status': [{ extension: 'backup', label: '마지막 백업', value: '2시간 전' }],
        },
    },
    {
        id: 'srv-2',
        name: '팰월드 친구들',
        module: 'palworld',
        status: 'stopped',
        port: 8211,
        module_settings: { port: 8211 },
    },
    {
        id: 'srv-3',
        name: '좀보이드 하드코어',
        module: 'zomboid',
        status: 'starting',
        start_time: now() - 20,
        port: 16261,
    },
    {
        id: 'srv-4',
        name: '크리에이티브',
        module: 'minecraft',
        status: 'stopped',
        port: 25566,
        server_version: '1.20.4',
    },
] : [];

const consoleLines = [
    '[12:00:01] [Server thread/INFO]: Starting minecraft server version 1.21.1',
    '[12:00:03] [Server thread/INFO]: Preparing level "world"',
    '[12:00:09] [Server thread/INFO]: Done (6.214s)! For help, type "help"',
    '[12:04:51] [Server thread/INFO]: Steve joined the game',
    "[12:05:12] [Server thread/WARN]: Can't keep up! Is the server overloaded?",
];

const mockSpans = (text: string) => {
    const found: [number, number, string][] = [];
    const add = (re: RegExp, token: string, group = 0) => {
        for (const m of text.matchAll(re)) {
            const start = m.index + m[0].indexOf(m[group]);
            found.push([start, start + m[group].length, token]);
        }
    };
    add(/^\[\d{2}:\d{2}:\d{2}\]/g, 'timestamp');
    add(/\[([^\]]+\/INFO)\]/g, 'dim', 1);
    add(/\[([^\]]+\/WARN)\]/g, 'warn', 1);
    add(/"[^"]*"/g, 'string');
    add(/\d+(?:\.\d+)?s\b/g, 'number');
    add(/Done/g, 'success');
    add(/(\w+) joined the game/g, 'player', 1);
    found.sort((a, b) => a[0] - b[0]);
    return found.filter((s, i) => i === 0 || s[0] >= found[i - 1][1]);
};

const ok = (v = {}) => Promise.resolve(v);

/** 데몬 `GET /api/guides` 흉내 (한국어 몇 개만) */
const mockGuides = [
    {
        id: 'first-start',
        group: 'start',
        icon: 'rocket',
        title: '처음 시작하기',
        summary: '디스코드 연결부터 첫 서버 시작까지',
        steps: [
            { id: 'discord', go: 'discord/connection', spot: 'discord.pair', text: '디스코드와 연결하면 친구들이 디스코드에서 서버를 시작·정지할 수 있어요. 나중에 해도 돼요.' },
            { id: 'module', action: 'modules', text: '서버를 만들려면 먼저 게임 모듈을 받아요.' },
            { id: 'server', action: 'page.servers', spot: 'server.add', text: '여기서 새 서버를 만들거나 쓰던 서버를 불러와요.' },
            { id: 'start', go: 'server/:first', spot: 'server.start', text: '준비됐으면 서버를 시작해 봐요.' },
        ],
        done: false,
        new: false,
        step: 1,
        progress: { done: 1, total: 4 },
    },
    {
        id: 'sonar',
        group: 'care',
        icon: 'sonar',
        title: '소나',
        summary: 'Ctrl+K · 찾고 열고 바로 실행',
        steps: [
            { text: 'Ctrl+K를 누르면 어디서든 소나가 열려요. 서버·설정·명령을 찾아 바로 열거나 실행해요.' },
            { action: 'sonar', text: '지금 열어 볼게요.' },
        ],
        done: false,
        new: true,
        step: 0,
    },
    {
        id: 'address',
        group: 'start',
        icon: 'globe',
        title: '게임 서버 주소 · 포트포워딩 확인',
        summary: '친구가 들어올 수 있게',
        steps: [
            { go: 'server/:first', spot: 'server.address', text: '친구에게 이 주소를 알려 주면 들어올 수 있어요.' },
            { go: 'server/:first/info', spot: 'port.check', text: '밖에서 들어올 수 있는지 사바쨩이 직접 확인해요. 막혀 있으면 공유기에서 포트포워딩을 해야 해요.' },
        ],
        done: false,
        new: false,
        step: 0,
    },
    {
        id: 'backup',
        group: 'care',
        icon: 'save',
        title: '백업 · 백업 복원',
        summary: '지금 상태를 남기고 언제든 되돌려요',
        steps: [
            { go: 'server/:first/maintenance', spot: 'server.tab.maintenance', text: '백업과 예약 작업은 서버마다 이 탭에 있어요.' },
            { go: 'server/:first/maintenance', spot: 'backup.create', text: '누르면 지금 서버 상태를 백업으로 남겨요.' },
            { spot: 'backup.restore', text: '남겨 둔 백업으로 언제든 되돌릴 수 있어요. 되돌리기 전에 지금 상태도 한 번 더 남겨요.' },
        ],
        done: false,
        new: false,
        step: 0,
    },
    {
        id: 'import',
        group: 'start',
        icon: 'folder',
        title: '쓰던 서버 불러오기',
        summary: '월드·설정을 그대로 두고 관리해요',
        steps: [{ action: 'addServer.migrate', text: '쓰던 서버 폴더를 고르면 그대로 불러와요.' }],
        done: true,
        new: false,
        step: 0,
    },
];

const mockBotSettings = {
    locale: 'auto',
    sleeping: false,
    music: { enabled: true, ui: true, queueLines: 10, refreshInterval: 5000, normalize: true },
};

interface MockPermission {
    guildId: string;
    ownerDiscordId: string;
    relayOwnerDiscordId: string | null;
    defaultLevel: number;
    preset: string;
    chatbotCap: number;
    members: Record<string, number>;
    commandLevels: Record<string, number>;
    presets: Record<string, Record<string, number>>;
}
const mockPerms: Record<string, MockPermission> = {};
const mockPermissions = (guildId: string) => {
    mockPerms[guildId] ??= {
        guildId,
        ownerDiscordId: 'u-1',
        relayOwnerDiscordId: guildId === 'guild-1' ? 'u-9' : null,
        defaultLevel: 1,
        preset: 'default',
        chatbotCap: 0,
        members: { 'u-2': 2, 'u-5': -1 },
        commandLevels: {},
        presets: {
            loose: { safe: 0, caution: 0, danger: 1 },
            default: { safe: 0, caution: 1, danger: 2 },
            strict: { safe: 1, caution: 2, danger: 3 },
        },
    };
    return mockPerms[guildId];
};
// 권한 계단 (GET /api/permissions/:guildId/commands): 데몬처럼 덮어쓰기 → 프리셋 순으로 요구 레벨을 정한다
const MOCK_STAIR_SERVERS = [
    { id: 'srv-1', name: '야생 서버', module: 'minecraft' },
    { id: 'srv-2', name: '팰월드 친구들', module: 'palworld' },
];
interface StairItem {
    name: string;
    title: string;
    kind: string;
    risk: string;
    fixed?: number;
    instance?: boolean;
}
const MOCK_STAIR_ITEMS: StairItem[] = [
    { name: 'instance.create', title: '서버 만들기', kind: 'admin', risk: 'caution' },
    { name: 'update.apply', title: '사바쨩 업데이트', kind: 'admin', risk: 'danger', fixed: 3 },
    { name: 'status', title: '상태', kind: 'query', risk: 'safe', instance: true },
    { name: 'start', title: '시작', kind: 'command', risk: 'caution', instance: true },
    { name: 'stop', title: '정지', kind: 'command', risk: 'caution', instance: true },
    { name: 'say', title: '공지', kind: 'command', risk: 'safe', instance: true },
    { name: 'kick', title: '플레이어 추방', kind: 'command', risk: 'caution', instance: true },
    { name: 'ban', title: '차단', kind: 'command', risk: 'danger', instance: true },
    { name: 'backup.restore', title: '백업 복원', kind: 'admin', risk: 'danger', instance: true },
];
const mockBoard = (guildId: string) => {
    const p = mockPermissions(guildId);
    const table = p.presets[p.preset] || p.presets.default;
    const entry = (it: StairItem, instance?: string) => {
        const key = instance ? `${instance}/${it.name}` : it.name;
        const preset = it.fixed ?? (it.kind === 'admin' ? (p.preset === 'strict' ? 3 : 2) : table[it.risk]);
        const own = it.fixed === undefined ? p.commandLevels[key] : undefined;
        return {
            key,
            keys: [key],
            instance: instance || null,
            name: it.name,
            title: it.title,
            kind: it.kind,
            risk: it.risk,
            level: own ?? preset,
            preset,
            overridden: own !== undefined,
            fixed: it.fixed !== undefined,
        };
    };
    const items = MOCK_STAIR_ITEMS.flatMap((it) =>
        it.instance ? MOCK_STAIR_SERVERS.map((s) => entry(it, s.id)) : [entry(it)],
    );
    return { guildId, instances: MOCK_STAIR_SERVERS, items };
};
// 주소 뒤에 ?daemon=stopped&bot=running 처럼 붙이면 상태 표시를 바꿔 볼 수 있다
const params = preview ? new URLSearchParams(window.location.search) : null;
const mockBot = params?.get('bot') || 'stopped';
const mockDaemonUp = params?.get('daemon') !== 'stopped';
const mockUpdate = params?.get('update'); // ok | fail
const mockNoServers = params?.get('servers') === '0'; // 빈 화면 보기
const mockFailed = params?.get('failed') // 불러오지 못한 모듈 보기
    ? [{ path: 'modules/terraria', error: "module.toml: unknown field 'protocl' (did you mean 'protocol'?)" }]
    : [];
const mockMac = params?.get('mac') === '1'; // 모듈 없이 처음 연 맥(Apple 실리콘) 보기
// 처음 시작하기 가이드 보기: ?discord=1 연결됨, ?started=0 아직 한 번도 안 켬, ?running=1 불러올 폴더의 서버가 켜져 있음
const mockDiscord = params?.get('discord') === '1';
const mockStarted = params?.get('started') !== '0';
const mockRunningFolder = params?.get('running') === '1';
const mockNoUpdates = params?.get('updates') === '0'; // 사바 스토리지: 모두 최신
let mockModulesInstalled = !mockMac && params?.get('modules') !== '0'; // ?modules=0 모듈 없이 처음 연 PC
const settings = {};
// 받을 수 있는 모듈 (릴레이 0.1.13 카탈로그 모양). 맥 보기에서는 데몬처럼 OS·CPU를 판정해 싣는다
const ICON = (m: string) => `https://raw.githubusercontent.com/WareAoba/saba-chan-modules/7c3454c70064459b8f4f82c1cd492e590e29e6cc/${m}/icon.png`;
const catalog: Record<string, Record<string, unknown>> = {
    minecraft: { display_name: 'Minecraft', display_names: { ko: '마인크래프트' }, description: 'Minecraft server management module with full lifecycle control', descriptions: { ko: '마인크래프트 서버 관리 모듈 (전체 수명주기 제어)' }, has_icon: true, version: '0.1.12', size_bytes: 713031, architectures: ['x86_64', 'aarch64'] },
    palworld: { display_name: 'Palworld', display_names: { ko: '팰월드' }, description: 'Palworld server management module', descriptions: { ko: '팰월드 서버 관리 모듈' }, has_icon: true, version: '0.1.12', size_bytes: 220201, architectures: ['x86_64'] },
    terraria: { display_name: 'Terraria', display_names: { ko: '테라리아' }, description: 'Terraria dedicated server', descriptions: { ko: '테라리아 데디케이티드 서버' }, has_icon: true, version: '0.1.5', size_bytes: 73400, platforms: ['windows', 'linux'], architectures: ['x86_64'] },
    zomboid: { display_name: 'Project Zomboid', display_names: { ko: '프로젝트 좀보이드' }, description: 'Project Zomboid dedicated server management module', descriptions: { ko: '프로젝트 좀보이드 전용 서버 관리 모듈 (전체 수명주기 제어)' }, has_icon: true, version: '0.1.11', size_bytes: 618659, architectures: ['x86_64'] },
};
const judged = (info: Record<string, unknown>) => {
    if (!mockMac) return { ...info, platform_supported: true };
    const os = Array.isArray(info.platforms) && !info.platforms.includes('macos');
    const arch = Array.isArray(info.architectures) && !info.architectures.includes('aarch64');
    return { ...info, platform_supported: !os && !arch, ...(os ? { unsupported_reason: 'os' } : arch ? { unsupported_reason: 'arch' } : {}) };
};

// biome-ignore lint/suspicious/noExplicitAny: 인자 모양이 호출마다 다른 가짜 api 함수
type MockFn = (...args: any[]) => unknown;

const impl: Record<string, MockFn> = {
    serverList: () => ok({ servers: mockNoServers ? [] : servers.map((s) => ({ ...s })) }),
    moduleList: () => ok({ modules: mockModulesInstalled ? modules : [], failed: mockFailed }),
    moduleInstallFromManifest: () => {
        mockModulesInstalled = true;
        return new Promise((r) => setTimeout(() => r({ success: true }), 600));
    },
    moduleManifest: () =>
        ok({ success: true, manifest: { modules: Object.fromEntries(Object.entries(catalog).map(([id, info]) => [id, judged(info)])) } }),
    instanceScheduleGet: () =>
        ok({
            success: true,
            schedule: [
                { action: 'backup', every_minutes: 120, enabled: true },
                { action: 'restart', at: '04:00', warn_minutes: [10, 1], enabled: true },
                { action: 'announce', every_minutes: 60, message: '디스코드에도 놀러 오세요!', enabled: false },
                { action: 'stop', at: '02:00', weekdays: ['sat', 'sun'], warn_minutes: [5], enabled: true },
                { action: 'start', at: '08:00', date: '2026-10-01', enabled: true },
            ],
            next_runs: [Math.floor(Date.now() / 1000) + 3600, Math.floor(Date.now() / 1000) + 7200, null, null, null],
            utc_offset_minutes: -new Date().getTimezoneOffset(),
            backup_keep: 10,
            backup_supported: true,
            announce_supported: true,
            save_supported: true,
        }),
    instanceScheduleSave: () => ok({ success: true }),
    instanceBackups: () =>
        ok({
            success: true,
            backups: [
                { name: 'mock-scheduled.zip', kind: 'scheduled', created: now() - 1800, size: 184_320_000 },
                { name: 'mock-pre-update.zip', kind: 'pre-update', created: now() - 86400, size: 180_100_000 },
                { name: 'mock-manual.zip', kind: 'manual', created: now() - 3 * 86400, size: 95_000_000 },
            ],
        }),
    instanceBackupCreate: () => ok({ success: true, backup: { name: 'new-manual.zip' } }),
    instanceBackupDelete: () => ok({ success: true }),
    instanceBackupRestore: () => ok({ success: true, restored: true }),
    instanceBackupExport: () => ok({ success: true, path: 'D:\\backup\\mock.zip', size: 95_000_000 }),
    instanceBackupImport: (_id: string, opts?: { preview?: boolean }) =>
        ok(
            opts?.preview
                ? { success: true, path: 'D:\\backup\\mock.zip', preview: { server: 'Mock', module: 'mock', created: now() - 86400, size: 95_000_000 } }
                : { success: true, backup: { name: 'mock-imported.zip' } },
        ),
    chatbotGet: () =>
        ok({
            success: true,
            settings: { enabled: true, ambientSeconds: 0 },
            guilds: { 'guild-1': { memo: '' } },
            hasApiKey: true,
        }),
    chatbotSave: (patch) =>
        ok({ success: true, settings: patch.settings || {}, guilds: {}, hasApiKey: true, sync: [] }),
    chatbotClearMemory: () => ok({ success: true }),
    chatbotModels: () =>
        ok({
            provider: 'openai',
            models: ['gpt-6-luna', 'gpt-6-mini'],
            selected: 'gpt-6-luna',
            effectiveModel: 'gpt-6-luna',
        }),
    chatbotCredit: () =>
        ok({
            provider: 'openai',
            balanceSupported: false,
            balance: null,
            usage: { month: '2026-10', calls: 42, input: 520000, cached: 310000, output: 18000 },
            exhaustedAt: null,
        }),
    chatbotMemoTemplate: () => ok({ success: true, locale: 'ko', template: '## 방 분위기\n<!-- 안내 -->\n' }),
    instanceValidate: () =>
        ok({
            success: false,
            issues: [
                {
                    code: 'JAVA_VERSION_TOO_OLD',
                    severity: 'critical',
                    message: 'Java 17은 이 버전에 너무 오래됐습니다',
                    solution: 'Java 21을 설치하세요',
                },
                {
                    code: 'LOW_RAM',
                    severity: 'warning',
                    message: '할당 메모리가 적습니다',
                    solution: '2GB 이상을 권장합니다',
                },
            ],
        }),
    instanceDiagnose: () => ok({ success: true, issues: [] }),
    instancePortCheck: (id) => ok({ instanceId: id, verdict: 'open', address: '203.0.113.7', publicAddress: true, nat: 'router', running: false, checkedAt: new Date().toISOString(), ports: [{ field: 'port', port: 25565, protocol: 'tcp', status: 'open' }] }),
    instancePortCheckLast: (id) => ok({ instanceId: id, verdict: 'not_checked' }),
    daemonDiagnostics: () =>
        ok({
            success: true,
            version: '0.1.5',
            pid: 4242,
            uptime_secs: 3725,
            listen_addr: '127.0.0.1:57474',
            data_dir: 'C:/Users/me/AppData/Roaming/saba-chan',
            token_file: { path: 'C:/Users/me/AppData/Roaming/saba-chan/.ipc_token', exists: true },
            extensions: { enabled: ['steamcmd'], enabled_but_missing: [] },
            modules: { count: 3 },
            recent_problems: [
                {
                    id: 1,
                    timestamp: Date.now() - 60000,
                    level: 'warn',
                    target: 'saba',
                    message: '디스크 응답이 느립니다',
                },
            ],
        }),
    migrationScanDir: () =>
        ok({
            success: true,
            matches: [{ name: 'minecraft', display_name: 'Minecraft: Java Edition' }],
            notices: mockRunningFolder ? ['server_running'] : [],
        }),
    openFolderDialog: () => ok('D:\\Servers\\survival'),
    settingsLoad: () => ok(settings),
    settingsSave: (s) => {
        Object.assign(settings, s);
        return ok({ success: true });
    },
    settingsGetPath: () => ok('C:/Users/me/AppData/Roaming/saba-chan/config.json'),
    botConfigLoad: () =>
        ok({
            prefixes: [],
            cloud: { relayUrl: 'https://relay.example', hostId: mockBot === 'stopped' ? '' : 'mock-host' },
            moduleAliases: { minecraft: '마크,mc' },
            commandAliases: {},
            instanceAliases: { 'srv-1': '야생' },
            nodeSettings: {
                'guild-1': {
                    allowedInstances: ['srv-1'],
                    memberPermissions: { 'u-3': { 'srv-1': ['stop', 'save-all'] } },
                },
            },
        }),
    moduleGetMetadata: (name) => {
        const mod = modules.find((m) => m.name === name);
        const aliases: Record<string, string[]> = { minecraft: ['minecraft', 'mc'], palworld: ['pal', '팰월드'], zomboid: ['좀보이드'] };
        return ok({
            metadata: {
                module_aliases: aliases[name] || [],
                command_aliases: {
                    start: { aliases: ['시작', '켜기'], description: '서버 시작' },
                    stop: { aliases: ['정지', '끄기'], description: '서버 정지' },
                    status: { aliases: ['상태'], description: '상태 보기' },
                },
                commands: mod?.commands || { fields: [] },
            },
        });
    },
    instanceStop: (id) => {
        servers = servers.map((s) => (s.id === id ? { ...s, status: 'stopped', start_time: null } : s));
        return ok({ success: true });
    },
    instanceRestart: (id) => {
        servers = servers.map((s) => (s.id === id ? { ...s, status: 'running', start_time: now() } : s));
        return ok({ success: true, stopped: true });
    },
    instanceRename: (id, name) => {
        if (servers.some((s) => s.name === name && s.id !== id))
            return ok({ success: false, error_code: 'name_taken' });
        servers = servers.map((s) => (s.id === id ? { ...s, name } : s));
        return ok({ success: true, id, name });
    },
    // 시스템 모니터: 데몬 /api/system/metrics 모양 (값은 조금씩 흔들린다)
    systemMetrics: () => {
        const jitter = (base: number, spread: number) => Math.max(0, base + (Math.random() - 0.5) * spread);
        const GB = 1024 ** 3;
        const MB = 1024 ** 2;
        const running = servers.filter((s) => s.status === 'running' || s.status === 'starting');
        const instances = servers.map((s, i) => {
            const on = running.includes(s);
            return {
                id: s.id,
                name: s.name,
                running: on,
                process_count: on ? 2 : 0,
                cpu_percent: on ? jitter(18 - i * 6, 6) : 0,
                memory_bytes: on ? (4.2 - i) * GB : 0,
                disk_read_bps: on ? jitter(2 * MB, 2 * MB) : 0,
                disk_write_bps: on ? jitter(1.5 * MB, 2 * MB) : 0,
            };
        });
        const instCpu = instances.reduce((a, i) => a + i.cpu_percent, 0);
        return ok({
            sampled_at_ms: Date.now(),
            window_ms: 2000,
            cpu: {
                cores: 16,
                total_percent: instCpu + jitter(14, 6),
                others_percent: jitter(14, 6),
                clock_mhz: Math.round(jitter(4800, 400)),
                temp_c: null,
            },
            memory: { total_bytes: 32 * GB, used_bytes: 19.6 * GB, others_bytes: 19.6 * GB - 6.4 * GB, clock_mhz: 6000 },
            disk_io: {
                read_bps: jitter(0.3 * MB, 0.4 * MB),
                write_bps: jitter(0.2 * MB, 0.3 * MB),
                source: 'physical',
                per_instance: false,
            },
            network: { rx_bps: jitter(3.2 * MB, 2 * MB), tx_bps: jitter(1.1 * MB, 1 * MB), per_instance: false },
            disks: [
                {
                    mount: 'C:\\',
                    total_bytes: 931 * GB,
                    available_bytes: 312 * GB,
                    others_bytes: 931 * GB - 312 * GB - 48 * GB,
                    instances: [
                        { id: 'srv-1', bytes: 21 * GB },
                        { id: 'srv-2', bytes: 9 * GB },
                        { id: 'srv-3', bytes: 14 * GB },
                        { id: 'srv-4', bytes: 4 * GB },
                    ],
                    sizes_at_ms: Date.now() - 30000,
                },
            ],
            volumes: [
                { mount: 'C:\\', name: 'Windows', kind: 'ssd', total_bytes: 931 * GB, available_bytes: 312 * GB, rpm: 0 },
                { mount: 'D:\\', name: 'Data', kind: 'hdd', total_bytes: 3726 * GB, available_bytes: 1229 * GB, rpm: 7200 },
            ],
            adapters: [
                { name: 'Ethernet', rx_bps: jitter(3.2 * MB, 2 * MB), tx_bps: jitter(1.1 * MB, 1 * MB) },
                { name: 'Wi-Fi', rx_bps: 0, tx_bps: 0 },
            ],
            gpus: [{ name: 'NVIDIA GeForce RTX 5090', util_percent: jitter(72, 10), clock_mhz: 2610, temp_c: jitter(64, 4) }],
            instances,
        });
    },
    // 부팅 뒤 몇 초 동안 Python 준비 진행을 흉내 낸다
    runtimePreflight: () => {
        const started = ((globalThis as { __mockPreflightStart?: number }).__mockPreflightStart ??= Date.now());
        const percent = Math.min(100, Math.round(((Date.now() - started) / 6000) * 100));
        const done = percent >= 100;
        return ok({
            phase: done ? 'preflight-done' : 'preflight-python',
            percent,
            complete: done,
            error: null,
            components: { python: done ? 'ok' : 'running' },
        });
    },
    instanceCommands: (id) => {
        const srv = servers.find((s) => s.id === id);
        const mod = modules.find((m) => m.name === srv?.module);
        return ok({
            commands: [
                // ready: 데몬처럼 켜진 서버의 모듈 명령만 지금 보낼 수 있다 (익스텐션 명령은 늘)
                ...(mod?.commands?.fields || []).map((f) => ({
                    ...f,
                    risk: f.risk || 'caution',
                    source: 'module',
                    ready: srv?.status === 'running',
                })),
                {
                    name: 'backup-now',
                    label: '지금 백업',
                    risk: 'caution',
                    source: 'extension',
                    extension: 'world-backup',
                    ready: true,
                },
            ],
        });
    },
    configReset: () => ok({ success: true, config: {} }),
    relayListHostNodes: () =>
        ok([
            { guildId: 'guild-1', guildName: '사바 마을' },
            { guildId: 'guild-2', guildName: '주말 게임방' },
        ]),
    ...mockStorage,
    dataExport: ({ secrets } = {}) =>
        ok({
            success: true,
            path: 'C:\\Users\\me\\saba-chan-export.zip',
            secrets: !!secrets,
            instances: [{ id: 'mc-1', name: '마크 서버' }],
            config: ['gui', 'chatbot'],
        }),
    dataImport: ({ path, dryRun, overwrite } = {}) =>
        ok({
            success: true,
            dryRun: !!dryRun,
            appVersion: '0.1.3',
            secrets: true,
            instances: {
                added: [{ id: 'pal-1', name: '팰월드' }],
                replaced: overwrite ? [{ id: 'mc-1', name: '마크 서버' }] : [],
                skipped: overwrite ? [] : [{ id: 'mc-1', name: '마크 서버', reason: 'exists' }],
            },
            missingModules: ['zomboid'],
            config: ['gui', 'chatbot'],
            nodeToken: 'kept',
            path: path || 'C:\\Users\\me\\saba-chan-export.zip',
        }),
    auditList: ({ instance, since, until } = {}) =>
        ok({
            entries: [
                {
                    ts: now() - 30,
                    source: 'discord',
                    user: '284019384710293847',
                    userName: '김치',
                    guild: '1029384756102938475',
                    action: 'command',
                    instanceId: 'mc-1',
                    instance: '마크 서버',
                    command: 'say',
                    args: '["안녕"]',
                    ok: true,
                    status: 200,
                },
                {
                    ts: now() - 600,
                    source: 'gui',
                    action: 'restart',
                    instanceId: 'mc-1',
                    instance: '마크 서버',
                    ok: true,
                    status: 200,
                },
                {
                    ts: now() - 3600,
                    source: 'schedule',
                    action: 'stop',
                    instanceId: 'pal-1',
                    instance: '팰월드',
                    ok: false,
                    status: 500,
                },
                {
                    ts: now() - 7200,
                    source: 'cli',
                    action: 'start',
                    instanceId: 'mc-1',
                    instance: '마크 서버',
                    ok: true,
                    status: 200,
                },
            ].filter((e) => (!instance || e.instanceId === instance) && (!since || e.ts >= since) && (!until || e.ts < until)),
        }),
    auditExport: () => ok({ success: true, path: 'C:\\Users\\me\\saba-chan-activity.csv', count: 4 }),
    daemonConsole: ({ since } = {}) => {
        const msgs = [
            ['info', 'IPC server listening on 127.0.0.1:57474'],
            ['info', '[Relay] heartbeat ok (2 guilds)'],
            ['info', '[Audit] discord 김치 → 마크 서버 command say'],
            ['warn', '[Monitor] PDH counter "Disk Bytes/sec" not ready, retrying'],
            ['info', '[Supervisor] 마크 서버 stdin: say 안녕'],
            ['error', '[Schedule] 팰월드 stop failed: process not running'],
        ];
        const all = msgs.map(([level, message], i) => ({
            id: i + 1,
            timestamp: Date.now() - (msgs.length - i) * 4000,
            level,
            target: 'saba_core',
            message,
        }));
        return ok({ lines: since === undefined ? all : all.filter((l) => l.id >= since) });
    },
    instanceLaunchPreview: (id, draft = {}, extra) => {
        if (id !== 'srv-2') return ok({ success: true, has_launch_args: false });
        // undefined·null이면 저장된 추가 인자로 계산한다 (데몬과 같다)
        const text = extra ?? '-useperfthreads -NoAsyncLoadingThread';
        const args = String(text).split(/\s+/).filter(Boolean);
        const portArg = args.find((a) => a.startsWith('-port='));
        const port = portArg ? portArg.slice(6) : draft.port;
        const bad = portArg && !/^\d+$/.test(port);
        const rest = args.filter((a) => a !== portArg);
        return ok({
            success: true,
            has_launch_args: true,
            command_line: ['PalServer.exe', `-port=${port ?? 8211}`, '-adminpassword=***', ...rest].join(' '),
            settings_from_args: portArg && !bad ? { port: Number(port) } : {},
            extra_args: rest,
            extra_args_text: text,
            errors: bad ? [{ arg: portArg, field: 'port', expected: 'port', got: port }] : [],
        });
    },
    relayNodeChannels: (guildId) => ok({ guildId, ...mockChannels }),
    relayNodeChannelsSave: (guildId, patch) => {
        Object.assign(mockChannels, patch);
        return ok({ guildId, ...mockChannels });
    },
    relayNodeModeration: (guildId) => ok({ guildId, ...mockModeration }),
    relayModChannel: (_guildId, channelId, patch) => {
        const c = mockModeration.channels.find((x) => x.id === channelId);
        if (!c) return ok({ success: false, error: 'channel_not_found' });
        if (patch.name) c.name = patch.name;
        if ('topic' in patch) c.topic = patch.topic;
        if ('slowmode' in patch) c.slowmode = patch.slowmode;
        if ('autoClear' in patch) c.autoClear = patch.autoClear;
        if ('lock' in patch) {
            c.locked =
                patch.lock === 'off'
                    ? null
                    : {
                          until:
                              patch.lock === 'forever' ? null : new Date(Date.now() + patch.lock * 60000).toISOString(),
                      };
        }
        return ok({ ...c });
    },
    relayModClear: () => ok({ deleted: 87, kept: 2, olderLeft: false }),
    relayModClearCheck: () => ok({ dryRun: true }),
    relayModMute: (_guildId, userId, body) => {
        mockModeration.mutes = mockModeration.mutes.filter((m) => m.userId !== userId);
        if (body.duration !== 'off') {
            mockModeration.mutes.push({
                userId,
                name: userId,
                avatarUrl: null,
                forever: body.duration === 'forever',
                until: new Date(
                    Date.now() + (body.duration === 'forever' ? 40319 : body.duration) * 60000,
                ).toISOString(),
            });
        }
        return ok({ result: body.duration === 'off' ? 'unmuted' : 'muted' });
    },
    // GUI ⇄ CLI 전환 (GET·POST /api/clients/launch)
    clientsLaunchable: () => ok({ cli: true, gui: true }),
    clientLaunch: () => ok({ success: true, pid: 4242 }),
    // 데몬 이벤트 스트림: 잠시 뒤 디스코드에서 실행한 명령 한 건
    onDaemonEvent: (cb) => {
        const timer = setTimeout(
            () =>
                cb({
                    id: 1,
                    type: 'action.run',
                    data: {
                        at: Math.floor(Date.now() / 1000),
                        source: 'discord',
                        userName: '김치',
                        guildName: '사바 마을',
                        action: 'stop',
                        instanceId: 'srv-1',
                        instance: '야생 서버',
                        ok: true,
                        status: 200,
                    },
                }),
            2500,
        );
        return () => clearTimeout(timer);
    },
    // 디스코드 봇 취향 설정 (GET/PATCH /api/discord/:guild/settings)
    discordSettingsGet: (guildId) => ok({ guildId, ...mockBotSettings, sync: { ok: true } }),
    discordSettingsSet: (guildId, patch) => {
        const { music, ...rest } = patch;
        Object.assign(mockBotSettings, rest);
        if (music) Object.assign(mockBotSettings.music, music);
        return ok({ success: true, settings: { guildId, ...mockBotSettings }, sync: { ok: true } });
    },
    // 데몬 액션 카탈로그 (GET /api/actions, POST …/:id/plan·run)
    actionsList: ({ instance } = {}) =>
        ok({
            actions: [
                { id: 'instance.list', kind: 'query', risk: 'safe', scope: 'none', title: '서버 목록' },
                { id: 'monitor.summary', kind: 'query', risk: 'safe', scope: 'none', title: '시스템 요약' },
                { id: 'server.start', kind: 'command', risk: 'caution', scope: 'instance', title: '서버 시작' },
                { id: 'server.stop', kind: 'command', risk: 'caution', scope: 'instance', title: '서버 정지' },
                { id: 'server.restart', kind: 'command', risk: 'caution', scope: 'instance', title: '서버 재시작' },
                ...(instance
                    ? [
                          {
                              id: 'server.command:say',
                              kind: 'command',
                              risk: 'caution',
                              scope: 'instance',
                              title: '전체 메시지',
                              input: {
                                  type: 'object',
                                  properties: { message: { type: 'string', title: '내용' } },
                                  required: ['message'],
                              },
                          },
                      ]
                    : []),
                { id: 'backup.create', kind: 'command', risk: 'caution', scope: 'instance', title: '백업 만들기' },
                { id: 'instance.delete', kind: 'admin', risk: 'danger', scope: 'instance', title: '서버 삭제' },
                {
                    id: 'instance.settings.set',
                    kind: 'admin',
                    risk: 'caution',
                    scope: 'instance',
                    title: '서버 설정 바꾸기',
                    cli: 'saba do instance.settings.set --server <server>',
                },
            ],
        }),
    actionsPlan: (id, { instance } = {}) =>
        ok({
            planId: `plan-${id}`,
            actionId: id,
            risk: id === 'instance.delete' ? 'danger' : 'caution',
            needsConfirm: id === 'instance.delete',
            summary: [
                { labelKey: 'instance', label: '서버', value: instance || '-' },
                { labelKey: 'effect', label: '하는 일', value: '서버 폴더와 설정을 지웁니다' },
            ],
        }),
    actionsRun: (id) =>
        ok({
            success: true,
            result: id === 'instance.list' ? { servers: ['야생 서버', '팰월드 친구들'] } : { message: 'ok' },
        }),
    // 데몬 P1 권한 (GET/PATCH /api/permissions/:guildId, PUT/DELETE …/members/:id)
    permissionsGet: (guildId) => ok(mockPermissions(guildId)),
    permissionsUpdate: (guildId, patch) => {
        const p = mockPermissions(guildId);
        const { commandLevels, ...rest } = patch || {};
        Object.assign(p, rest);
        // 프리셋은 한 번 적용하는 틀이다 (데몬과 같이 명령별 레벨을 지운다)
        if (rest.preset) p.commandLevels = {};
        for (const [k, v] of Object.entries((commandLevels || {}) as Record<string, number | null>)) {
            if (v === null) delete p.commandLevels[k];
            else p.commandLevels[k] = v;
        }
        if (rest.ownerDiscordId) p.relayOwnerDiscordId = null;
        return ok(p);
    },
    permissionsCommands: (guildId) => ok(mockBoard(guildId)),
    permissionsSetMember: (guildId, id, level) => {
        const p = mockPermissions(guildId);
        if (id === p.ownerDiscordId) return ok({ error: 'owner', error_code: 'owner_fixed' });
        p.members[id] = level;
        return ok(p);
    },
    // 가져오기 후보 (데몬이 릴레이에 남은 부여값에서 데몬과 다른 것만 고른다)
    permissionsImportCandidates: (guildId) =>
        ok({
            success: true,
            candidates:
                guildId === 'guild-1' && mockPermissions(guildId).members['u-4'] !== 1
                    ? [{ id: 'u-4', username: 'sabafan', displayName: '사바팬', level: 1 }]
                    : [],
        }),
    permissionsImport: (guildId, ids: string[]) => {
        const p = mockPermissions(guildId);
        for (const id of ids) if (id === 'u-4') p.members[id] = 1;
        return ok({ ...p, imported: ids.map((id) => ({ id, level: 1 })) });
    },
    permissionsRemoveMember: (guildId, id) => {
        delete mockPermissions(guildId).members[id];
        return ok({ success: true });
    },
    relayListNodeMembers: (guildId) =>
        ok({
            members:
                guildId === 'guild-1'
                    ? [
                          { id: 'u-1', username: 'wareaoba', displayName: '아오바' },
                          { id: 'u-2', username: 'mint', displayName: '민트' },
                          { id: 'u-3', username: 'newbie01', displayName: '뉴비' },
                          { id: 'u-4', username: 'sabafan', displayName: '사바팬' },
                      ]
                    : [{ id: 'u-1', username: 'wareaoba', displayName: '아오바' }],
            partial: false,
        }),
    relayBotInvite: () => ok({ url: 'https://discord.com/oauth2/authorize?client_id=0&scope=bot' }),
    relayInitiatePairing: () =>
        ok({ code: 'K7Q2-M9', expiresAt: new Date(Date.now() + 297000).toISOString(), pollSecret: 'x' }),
    relayPollPairingStatus: () => ok({ status: 'pending' }),
    discordBotStatus: () => ok(mockBot === 'stopped' ? 'stopped' : 'running'),
    relayCheckHostStatus: () => ok(mockBot === 'running' ? { online: true } : { error: 'offline' }),
    daemonStatus: () => ok({ running: mockDaemonUp }),
    updaterLastResult: ({ clear } = {}) =>
        ok({
            success: true,
            version: '0.1.3',
            notes: '- 디스코드 서버별 챗봇·음악 채널 배정\n- 업데이트 결과 알림과 패치노트',
            result:
                !mockUpdate || clear
                    ? null
                    : {
                          timestamp: now(),
                          success: mockUpdate === 'ok',
                          updated_components: mockUpdate === 'ok' ? ['saba-core', 'saba-chan-gui'] : ['saba-chan-gui'],
                          failed: mockUpdate === 'ok' ? [] : ['saba-core'],
                          message: mockUpdate === 'ok' ? '' : '데몬 파일을 교체하지 못했어요 (사용 중)',
                      },
        }),
    extensionList: () =>
        ok({
            extensions: [
                { id: 'steamcmd', name: 'SteamCMD', version: '1.2.0', enabled: true, trust: 'verified', description: 'SteamCMD로 게임 서버를 받고 업데이트합니다' },
                { id: 'desktop-pet', name: '데스크톱 펫', version: '0.2.0', enabled: false, trust: 'verified', description: '바탕화면에 사바쨩이 놀러 옵니다' },
            ],
        }),
    // 사바 스토리지 (브라우저 미리보기): ?updates=0 이면 모두 최신
    updaterStatus: () =>
        ok({
            success: true,
            components: [
                { component: 'saba-core', kind: 'app', display_name: 'Saba Core', current_version: '0.1.13', latest_version: '0.1.14', update_available: !mockNoUpdates },
                { component: 'gui', kind: 'app', display_name: 'GUI', current_version: '0.1.13', latest_version: '0.1.14', update_available: !mockNoUpdates },
                { component: 'cli', kind: 'app', display_name: 'CLI', current_version: '0.1.14', update_available: false },
                { component: 'installer', kind: 'app', display_name: 'Installer', current_version: '0.1.13', latest_version: '0.1.14', update_available: !mockNoUpdates },
                { component: 'module-minecraft', kind: 'module', display_name: 'Minecraft', current_version: '1.2.0', latest_version: '1.3.0', update_available: !mockNoUpdates },
                { component: 'ext-steamcmd', kind: 'extension', display_name: 'SteamCMD', current_version: '1.2.0', latest_version: '1.3.0', update_available: !mockNoUpdates },
            ],
        }),
    updaterGetConfig: () => ok({ config: { enabled: true, channel: 'beta', auto_download: true, auto_apply: true } }),
    updaterVersions: () => ok({ channel: 'beta', installed: '0.1.13', kept_previous: null, latest: '0.1.14', held_until_newer_than: null }),
    storeIcon: (key: string) => ok(key.startsWith('module-') ? ICON(key.slice('module-'.length)) : undefined),
    extensionFetchManifest: () =>
        ok({
            success: true,
            extensions: [
                { id: 'steamcmd', name: 'SteamCMD', version: '1.3.0', author: 'WareAoba' },
                { id: 'desktop-pet', name: 'Desktop Pet', version: '0.2.0', author: 'WareAoba' },
                { id: 'music-bot', name: 'Music Bot', version: '0.4.1', author: 'WareAoba', description: 'Plays music in Discord voice channels', descriptions: { ko: '디스코드 음성 채널에서 음악을 틀어 줍니다' } },
                { id: 'backup-cloud', name: 'Cloud Backup', version: '0.1.0', author: 'WareAoba', description: 'Uploads backups to cloud storage', descriptions: { ko: '백업을 클라우드 저장소에 올립니다' } },
            ],
            updates: mockNoUpdates ? [] : [{ id: 'steamcmd', latest_version: '1.3.0' }],
        }),
    relayMcpGrant: () => ok({ grants: [{ id: 'mock-1', clientName: 'Claude', createdAt: '2026-10-28T00:00:00Z', lastUsedAt: '2026-10-28T01:00:00Z' }], url: 'https://saba-chan.online/mcp' }),
    relayMcpGrantRevoke: () => ok({ success: true }),
    relayPrivacyErase: () => ok({ url: 'https://saba-chan.online/legal/erase#mock.secret' }),
    relayPrivacyEraseStatus: () => ok({ status: 'pending' }),
    onboarding: () => {
        const steps = [
            { id: 'discord', done: mockDiscord, optional: false },
            { id: 'module', done: mockModulesInstalled, optional: false },
            { id: 'server', done: !mockNoServers, optional: false },
            { id: 'start', done: !mockNoServers && mockStarted, optional: false },
            { id: 'chatbot', done: false, optional: true },
        ];
        return ok({ steps, next: steps.find((st) => !st.optional && !st.done)?.id ?? null });
    },
    guides: () => ok({ guides: mockGuides.map((g) => ({ ...g, steps: g.steps.map((st) => ({ ...st })) })), groups: ['start', 'care', 'discord', 'more'] }),
    guideUpdate: (id: string, body: { opened?: boolean; step?: number; finished?: boolean }) => {
        const g = mockGuides.find((x) => x.id === id);
        if (g) {
            if (body.opened) g.new = false;
            if (typeof body.step === 'number') g.step = body.step;
            if (body.finished) g.done = true;
        }
        return ok({ success: true });
    },
    extensionInitStatus: () => ok({ initializing: false, in_progress: {} }),
    getAppVersion: () => ok('0.1.1'),
    languageGet: () => ok('ko'),
    playSound: () => undefined,
    soundHold: () => undefined,
    noticesList: async () => ({ success: true, notices: [], unread: 0 }),
    noticesRead: async () => ({ success: true, unread: 0 }),
    noticeRemove: async () => ({ success: true }),
    noticesClear: async () => ({ success: true, removed: 0 }),
    languageSet: () => ok(),
    shellOpenExternal: () => ok(),
    // spans를 달라고 하면(하이라이트 켬) 데몬처럼 조각 토큰을 붙인다: 시각·스레드/레벨·따옴표·숫자·플레이어
    managedConsole: (_id, since = 0, _count, opts) =>
        ok({
            lines: consoleLines
                .map((content, i) => ({
                    id: i + 1,
                    content,
                    source: 'stdout',
                    level: content.includes('/WARN]') ? 'warn' : 'info',
                    ...(opts?.spans ? { spans: mockSpans(content) } : {}),
                }))
                // 앱에서 보낸 명령 한 줄 (보낸 줄 모양 확인용)
                .concat({ id: consoleLines.length + 1, content: 'list', source: 'input', level: 'info', by: { source: 'gui' } } as never)
                .filter((l) => l.id >= since),
            stdin_available: true,
        }),
    serverStart: (name) => {
        servers = servers.map((s) => (s.name === name ? { ...s, status: 'running', start_time: now() } : s));
        return ok({ success: true });
    },
    instanceStart: (id) => {
        servers = servers.map((s) => (s.id === id ? { ...s, status: 'running', start_time: now() } : s));
        return ok({ success: true });
    },
    onStatusUpdate: (cb) => setTimeout(() => cb({ step: 'ready', message: 'ready' }), 50),
};

if (preview) {
    const noop = () => ok({});
    window.api = new Proxy(impl, {
        get(target, prop) {
            if (prop in target) return target[prop as string];
            if (typeof prop === 'string' && (prop.startsWith('on') || prop.startsWith('off'))) return () => {};
            return noop;
        },
    }) as unknown as SabaApi;
}
