import { createHash } from 'node:crypto';
import { readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

// 실패한 import()를 브라우저가 기억해도 같은 페이지에서 다시 받을 수 있게 언어별 JSON을 만든다.
function localeAssets() {
    const assets = new Map();
    return {
        name: 'web-locales',
        config(_, { command }) {
            const names = {};
            const startup = {};
            const root = path.resolve(import.meta.dirname, '../locales');
            for (const dir of readdirSync(root, { withFileTypes: true })) {
                if (!dir.isDirectory()) continue;
                const read = (ns) => JSON.parse(readFileSync(path.join(root, dir.name, ns + '.json'), 'utf8'));
                const web = read('web');
                // 전체 번역을 받지 못했을 때도 안내와 재시도 문구는 볼 수 있다.
                startup[dir.name] = { failed: web.startup_failed, retry: web.relay.retry };
                if (command !== 'build') continue;
                const source = JSON.stringify({ web, common: read('common'), gui: read('gui') });
                const hash = createHash('sha256').update(source).digest('hex').slice(0, 12);
                names[dir.name] = `assets/locale-${dir.name}-${hash}.json`;
                assets.set(names[dir.name], source);
            }
            return {
                define: {
                    __WEB_CATALOGS__: JSON.stringify(command === 'build' ? names : null),
                    __WEB_STARTUP__: JSON.stringify(startup),
                },
            };
        },
        buildStart() {
            for (const [fileName, source] of assets) this.emitFile({ type: 'asset', fileName, source });
        },
    };
}

// 사바쨩 웹: Caddy 가 /remote/ 아래에 정적으로 둔다 (server-chan deploy/caddy/Caddyfile). 웹소켓도 이 경로 아래 ws (src/main.tsx)
export default defineConfig({
    plugins: [react(), localeAssets()],
    base: '/remote/',
    build: {
        outDir: 'dist',
        sourcemap: false,
        rolldownOptions: {
            output: {
                codeSplitting: {
                    groups: [
                        // 첫 화면의 라이브러리를 함께 받아 앱을 고쳐도 캐시를 재사용한다.
                        { name: 'vendor', test: /[\\/]node_modules[\\/]/, entriesAware: true },
                    ],
                },
            },
        },
    },
    server: { port: 5174, strictPort: true },
    resolve: {
        alias: {
            // GUI 에서 가져다 쓰는 것은 src/test/guiImports.test.ts 의 목록만
            '@gui': path.resolve(import.meta.dirname, '../saba-chan-gui/src'),
            '@locales': path.resolve(import.meta.dirname, '../locales'),
            // 로고·사바쨩 그림 (src/art.ts 의 목록만)
            '@art': path.resolve(import.meta.dirname, '../saba-chan-gui/public'),
        },
        // GUI 파일이 부르는 라이브러리도 이 폴더의 것 하나만 쓴다
        dedupe: ['react', 'react-dom', 'i18next', 'react-i18next', 'zustand', 'clsx', 'radix-ui'],
    },
    test: {
        globals: true,
        environment: 'jsdom',
        include: ['src/test/**/*.test.{ts,tsx}'],
    },
});
