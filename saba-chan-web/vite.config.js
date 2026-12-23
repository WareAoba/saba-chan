import path from 'node:path';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

// 사바쨩 웹: Caddy 가 /remote/ 아래에 정적으로 둔다 (server-chan deploy/caddy/Caddyfile). 웹소켓도 이 경로 아래 ws (src/main.tsx)
export default defineConfig({
    plugins: [react()],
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
                        // 번역은 선택한 언어와 영어를 각각 한 번만 요청한다.
                        {
                            name: (id) => `locale-${path.basename(path.dirname(id))}`,
                            test: /[\\/]locales[\\/][^\\/]+[\\/](common|gui|web)\.json$/,
                        },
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
