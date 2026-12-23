import path from 'node:path';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

// https://vitejs.dev/config/
export default defineConfig({
  plugins: [react()],
  base: './',
  build: {
    outDir: 'build',
    sourcemap: false, // 프로덕션: sourcemap 비활성화
    rolldownOptions: {
      output: {
        codeSplitting: {
          groups: [
            // 라이브러리는 화면을 고쳐도 캐시를 재사용한다.
            { name: 'vendor-react', test: /[\\/]node_modules[\\/](react|react-dom|scheduler)[\\/]/ },
            { name: 'vendor-i18n', test: /[\\/]node_modules[\\/](i18next|react-i18next)[\\/]/ },
            { name: 'vendor-ui', test: /[\\/]node_modules[\\/](@radix-ui|@floating-ui|radix-ui)[\\/]/ },
            // 한 언어의 번역을 한 번에 받는다. 영어 외에는 선택한 언어만 읽는다.
            {
              name: (id) => `locale-${path.basename(path.dirname(id))}`,
              test: /[\\/]locales[\\/][^\\/]+[\\/](common|gui|daemon)\.json$/,
            },
            // 공유 화면이 번역을 읽기 전에 브리지를 설치한다. 설정은 메인 창에서만 읽는다.
            { name: 'shell', test: /[\\/]src[\\/](api|dev|components)[\\/]/, tags: ['$initial'] },
            { name: 'settings', test: /[\\/]components[\\/]Modals[\\/]SettingsModal\.tsx$/, entriesAware: true },
          ],
        },
      },
    },
  },
  server: {
    port: 5173,
    strictPort: true,
  },
  resolve: {
    alias: {
      '@': path.resolve(import.meta.dirname, './src'),
    },
  },
  test: {
    globals: true,
    environment: 'jsdom',
    setupFiles: './src/setupTests.ts',
    css: true,
    include: ['src/test/**/*.test.{ts,tsx}'],
    testTimeout: 20000,
  },
});
