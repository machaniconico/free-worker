import { useEffect, useRef, useState } from 'react';
import { api } from '../api.js';

interface AuditEntry {
  id?: string;
  entityType?: string;
  action?: string;
  entityId?: string;
  actorId?: string;
  createdAt?: string;
  detail?: unknown;
  [k: string]: unknown;
}

interface Verification {
  ok: boolean;
  chainedCount: number;
  legacyCount: number;
  headId: number;
  headHash: string | null;
  breakCount: number;
  firstBreak: { kind: string; id: number | null } | null;
  checkedAt: string;
  limitations: string[];
}

const breakLabels: Record<string, string> = {
  anchor_unsealed: '移行時の記録が未確定です。',
  legacy_modified: '移行前のログが記録と一致しません。',
  unchained_row: 'ハッシュがないログがあります。',
  prev_hash_mismatch: '直前のログとのつながりが一致しません。',
  entry_hash_mismatch: 'ログの内容とハッシュが一致しません。',
};

export function VerificationResult({ report }: { report: Verification }) {
  const { firstBreak } = report;
  return <div className="u-overflow-wrap-anywhere">
    <p className={report.ok ? 'u-color-accent-2' : 'error'}>
      <strong>{report.ok ? '不整合は見つかりませんでした' : `不整合が ${report.breakCount} 件あります`}</strong>
    </p>
    {firstBreak && <p>最初の不整合 {firstBreak.id != null && `（ID ${firstBreak.id}）`}
      {breakLabels[firstBreak.kind] ?? firstBreak.kind}</p>}
    <p>検証日時　{new Date(report.checkedAt).toLocaleString('ja-JP')}</p>
    <p>連鎖の検証 {report.chainedCount} 件 ／ 移行前のログ（レガシー）{report.legacyCount} 件</p>
    <p>末尾 ID　{report.headId}<br />末尾ハッシュ　<code>{report.headHash ?? 'なし'}</code></p>
    {report.limitations.map(limit => <p key={limit} className="muted">
      {limit === 'tail_truncation_requires_expected_head'
        ? 'この検証だけでは末尾の削除を検知できません。照合用に末尾 ID とハッシュを別の場所に控えてください。'
        : limit}
    </p>)}
  </div>;
}

function AuditVerification() {
  const [report, setReport] = useState<Verification | null>(null);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);
  async function verify() {
    setBusy(true);
    setFailed(false);
    setReport(null);
    try {
      setReport(await api.get<Verification>('/api/audit/verify'));
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  }
  return <section className="card">
    <h2>監査ログのハッシュ連鎖</h2>
    <p>絞り込みにかかわらず、すべてのログを検証します。</p>
    <button className="btn" disabled={busy} onClick={() => void verify()}>
      {busy ? '検証中…' : '改ざん検証を実行'}
    </button>
    {failed && <p role="alert" className="error">検証できませんでした。もう一度実行してください。</p>}
    <div role="status" aria-busy={busy}>{report && <VerificationResult report={report} />}</div>
  </section>;
}

export function AuditPage() {
  const [entries, setEntries] = useState<AuditEntry[]>([]);
  const [entityType, setEntityType] = useState('');
  const [action, setAction] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const debounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    if (debounceRef.current) clearTimeout(debounceRef.current);
    debounceRef.current = setTimeout(() => {
      setLoading(true);
      const params = new URLSearchParams();
      if (entityType) params.set('entityType', entityType);
      if (action) params.set('action', action);
      const qs = params.toString();
      api.get<AuditEntry[]>(`/api/audit${qs ? '?' + qs : ''}`)
        .then(setEntries)
        .catch((e: unknown) => setError(String(e)))
        .finally(() => setLoading(false));
    }, 350);
    return () => {
      if (debounceRef.current) clearTimeout(debounceRef.current);
    };
  }, [entityType, action]);

  return (
    <div>
      <h1>監査ログ</h1>
      <p className="lead">システム操作の履歴を確認します。フィルタで絞り込みができます。</p>

      <AuditVerification />
      <div className="u-d-flex u-gap-12 u-align-items-center u-mt-16 u-wrap">
        <div className="field u-margin-0">
          <span>エンティティ種別</span>
          <input
            type="text"
            value={entityType}
            onChange={(e) => setEntityType(e.target.value)}
            placeholder="例: product"
            className="u-padding-8-10 u-radius-m u-bordered u-inset u-color-text"
          />
        </div>
        <div className="field u-margin-0">
          <span>アクション</span>
          <input
            type="text"
            value={action}
            onChange={(e) => setAction(e.target.value)}
            placeholder="例: create"
            className="u-padding-8-10 u-radius-m u-bordered u-inset u-color-text"
          />
        </div>
        <button
          type="button"
          className="btn"
          onClick={() => void api.downloadCsv('/api/audit/export', 'audit_logs.csv').catch((e: unknown) => setError(String(e)))}
        >
          CSVエクスポート
        </button>
      </div>

      {error && <p className="error">{error}</p>}
      {loading && <p className="u-color-muted">読み込み中…</p>}

      <section className="card">
        <h2>ログ一覧</h2>
        {!loading && entries.length === 0 && !error && (
          <p className="u-color-muted">ログがありません。</p>
        )}
        {entries.length > 0 && (
          <table className="data-table">
            <thead>
              <tr>
                <th>日時</th>
                <th>エンティティ種別</th>
                <th>アクション</th>
                <th>エンティティID</th>
                <th>アクターID</th>
              </tr>
            </thead>
            <tbody>
              {entries.map((e, i) => (
                <tr key={e.id ?? i}>
                  <td className="u-fs-12 u-white-space-nowrap">{String(e.createdAt ?? '—')}</td>
                  <td><span className="badge badge-default">{String(e.entityType ?? '—')}</span></td>
                  <td><span className="badge badge-muted">{String(e.action ?? '—')}</span></td>
                  <td className="u-font-family-monospace u-fs-12">{String(e.entityId ?? '—')}</td>
                  <td className="u-font-family-monospace u-fs-12">{String(e.actorId ?? '—')}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>
    </div>
  );
}
