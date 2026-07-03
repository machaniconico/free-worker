import Fastify, { type FastifyInstance } from 'fastify';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { bootstrap, type DB } from '@free-worker/core';
import { registerSettingsRoutes } from '../src/routes/settings.js';

declare module 'fastify' {
  interface FastifyInstance {
    db: DB;
  }
}

let app: FastifyInstance;
let db: DB;

beforeEach(async () => {
  db = bootstrap({ filename: ':memory:' });
  app = Fastify({ logger: false });
  app.decorate('db', db);
  await app.register(registerSettingsRoutes, { prefix: '/api/settings' });
});

afterEach(async () => {
  await app.close();
  db.close();
});

describe('settingsRoutes', () => {
  it('returns AI settings defaults with assistance disabled', async () => {
    const res = await app.inject({ method: 'GET', url: '/api/settings/ai' });

    expect(res.statusCode).toBe(200);
    expect(res.json()).toEqual({ enabled: false, provider: 'none' });
  });

  it('updates and persists AI settings without calling external services', async () => {
    const updated = await app.inject({
      method: 'PUT',
      url: '/api/settings/ai',
      payload: {
        enabled: true,
        provider: 'lmstudio',
        endpoint: 'http://127.0.0.1:1234',
        model: 'local-model',
      },
    });
    expect(updated.statusCode).toBe(200);
    expect(updated.json()).toMatchObject({
      enabled: true,
      provider: 'lmstudio',
      endpoint: 'http://127.0.0.1:1234',
      model: 'local-model',
    });

    const fetched = await app.inject({ method: 'GET', url: '/api/settings/ai' });
    expect(fetched.statusCode).toBe(200);
    expect(fetched.json()).toMatchObject({
      enabled: true,
      provider: 'lmstudio',
      endpoint: 'http://127.0.0.1:1234',
      model: 'local-model',
    });
  });

  it('returns 400 for invalid AI provider payloads', async () => {
    const res = await app.inject({
      method: 'PUT',
      url: '/api/settings/ai',
      payload: { provider: 'openai' },
    });

    expect(res.statusCode).toBe(400);
    expect(res.json()).toMatchObject({
      error: 'invalid_provider',
      allowed: ['none', 'ollama', 'lmstudio', 'gemini_flash'],
    });
  });
});
