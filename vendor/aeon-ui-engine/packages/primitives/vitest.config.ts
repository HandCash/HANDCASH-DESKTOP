import { defineConfig } from 'vitest/config'

export default defineConfig({
  test: {
    environment: 'node',
    maxWorkers: '50%',
    include: ['src/**/*.test.ts', 'src/__tests__/**/*.test.ts'],
  },
})
