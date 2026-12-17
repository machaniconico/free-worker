import { randomBytes } from 'node:crypto';
import type { DB } from './db/connection.js';

export interface AuditEntry {
  actor?: string;
  action: 'create' | 'update' | 'delete' | string;
  entityType: string;
  entityId?: string | number | null;
  before?: unknown;
  after?: unknown;
}

/**
 * 監査ログを1件記録する。重要データの create/update/delete で呼ぶ。
 * before/after は JSON 文字列化して保存する。
 */
export function writeAudit(db: DB, entry: AuditEntry): void {
  db.prepare(
    `INSERT INTO audit_logs (actor, action, entity_type, entity_id, before_json, after_json)
     VALUES (@actor, @action, @entityType, @entityId, @before, @after)`,
  ).run({
    actor: entry.actor ?? 'local_user',
    action: entry.action,
    entityType: entry.entityType,
    entityId: entry.entityId == null ? null : String(entry.entityId),
    before: entry.before === undefined ? null : JSON.stringify(entry.before),
    after: entry.after === undefined ? null : JSON.stringify(entry.after),
  });
}

/** Keep a recoverable local row preimage separate from the public audit log. */
export function backupDeletedRow(db: DB, actor: string, entityType: string, entityId: number, row: unknown): void {
  const key = 'row_backup:' + entityType + ':' + entityId + ':' + randomBytes(16).toString('hex');
  const value = JSON.stringify(row, (_key, field: unknown) => typeof field === 'bigint' ? field.toString() : field);
  db.prepare('INSERT INTO app_settings (key, value) VALUES (?, ?)').run(key, value);
  writeAudit(db, {
    actor,
    action: 'create',
    entityType: 'row_backup',
    entityId: key,
    after: { entityType, entityId },
  });
}
