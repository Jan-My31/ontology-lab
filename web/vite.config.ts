import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

// 开发时把 /api 转发到 objectstack dev（默认 3000 端口），
// 浏览器看到的是同源请求，会话 Cookie（HttpOnly, SameSite=Lax）可以直接带上。
const proxy = {
  '/api': {
    target: process.env.ORDER_LAB_API ?? 'http://localhost:3000',
    changeOrigin: false,
  },
};

export default defineConfig({
  plugins: [react()],
  server: { port: 5173, proxy },
  preview: { port: 4173, proxy },
});
