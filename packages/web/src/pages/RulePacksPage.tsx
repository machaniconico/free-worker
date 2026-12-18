import { useQuestion } from '../components/ConfirmDialog.js';
import { useSearchParams } from 'react-router-dom';
import { parseYearInput } from '../lib/yearOptions.js';
import { missingTarget, useAgendaFocus } from '../lib/agenda.js';
import { useCallback, useEffect, useState } from 'react';
import { api, isTauriDesktop, type RulePackMeta } from '../api.js';

export function RulePacksPage() {
  if (!isTauriDesktop()) {
    return <><h1>ルールパック</h1><p>ルールパックはデスクトップ版で管理できます。</p></>;
  }
  return <DesktopRulePacksPage />;
}

function DesktopRulePacksPage() {
  const ask = useQuestion();
  const [packs, setPacks] = useState<RulePackMeta[] | null>(null);
  const [params] = useSearchParams();
  const year = parseYearInput(params.get('fiscalYear') ?? '');
  const packId = params.get('packId');
  const match = packs?.find(p => p.fiscalYear === year && (!packId || p.packId === packId));
  useAgendaFocus(match ? 'agenda-pack' : year && !packId ? 'agenda-year' : null, !!packs);
  const [pending, setPending] = useState(false);
  const [status, setStatus] = useState('');
  const [error, setError] = useState('');

  const load = useCallback(async () => {
    setPacks(await api.get<RulePackMeta[]>('/api/rule-packs'));
  }, []);

  useEffect(() => {
    void load().catch((err: unknown) => setError(message(err)));
  }, [load]);

  async function run(operation: () => Promise<string>) {
    setPending(true);
    setError('');
    setStatus('');
    try {
      const feedback = await operation();
      await load();
      setStatus(feedback);
    } catch (err) {
      setError(message(err));
    } finally {
      setPending(false);
    }
  }

  return (
    <>
      <h1>ルールパック</h1>
      {(params.has('missing') || (packs && params.has('fiscalYear') && (!year || (packId && !match)))) &&
        <p role="status">{missingTarget}</p>}
      {year && !packId && packs && !match && <p id="agenda-year" tabIndex={-1}>{year}年分は未登録です。</p>}
      <p className="lead">年分ごとの税務ルールを取り込み、有効にするパックを選べます。</p>
      <section className="card" aria-labelledby="pack-list-heading" aria-busy={pending}>
        <h2 id="pack-list-heading">登録済みのルールパック</h2>
        <button type="button" className="btn primary" disabled={pending} onClick={() => void run(async () => {
          const pack = await api.importRulePackFile();
          return pack ? `${pack.packId} を確認しました。` : '';
        })}>JSON ファイルを取り込む</button>
        {error && <p className="error" role="alert">{error}</p>}
        <p className="saved" role="status">{status}</p>
        {packs === null && !error && <p>読み込み中…</p>}
        {packs?.length === 0 && <p>登録済みのルールパックはありません。</p>}
        {packs && packs.length > 0 && (
          <div className="rule-packs-table">
            <table className="data-table">
              <thead><tr>
                <th scope="col">年分・パック</th>
                <th scope="col">出典確認日</th>
                <th scope="col">状態</th>
                <th scope="col">操作</th>
              </tr></thead>
              <tbody>{packs.map((pack) => (
                <tr key={pack.packId} id={match === pack ? 'agenda-pack' : undefined} tabIndex={-1}>
                  <td><strong>{pack.fiscalYear}年分</strong><br />{pack.packId}</td>
                  <td>{pack.checkedOn}</td>
                  <td>{pack.isActive ? '有効' : '無効'}・{pack.sourceOrigin === 'bundled' ? '同梱' : '取込'}</td>
                  <td>
                    {!pack.isActive && (
                      <button type="button" className="btn" disabled={pending}
                        aria-label={`${pack.packId} を有効にする`}
                        onClick={() => void run(async () => {
                          await api.post(`/api/rule-packs/${encodeURIComponent(pack.packId)}/activate`);
                          return `${pack.packId} を有効にしました。`;
                        })}>有効にする</button>
                    )}
                    {!pack.isActive && pack.sourceOrigin === 'imported' && (
                      <button type="button" className="btn" disabled={pending} aria-label={`${pack.packId} を削除`}
                        onClick={async () => {
                          if (!await ask(`${pack.packId} を削除しますか？`)) return;
                          void run(async () => {
                            await api.del(`/api/rule-packs/${encodeURIComponent(pack.packId)}`);
                            return `${pack.packId} を削除しました。`;
                          });
                        }}>削除</button>
                    )}
                  </td>
                </tr>
              ))}</tbody>
            </table>
          </div>
        )}
      </section>
    </>
  );
}

function message(error: unknown): string {
  if (error instanceof Error) {
    const data = (error as Error & { data?: { message?: unknown } }).data;
    return typeof data?.message === 'string' ? data.message : error.message;
  }
  return String(error);
}
