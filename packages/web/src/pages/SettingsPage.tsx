import { toJapaneseError } from "../lib/format.js";
import { useEffect, useState } from 'react';
import { Link } from 'react-router-dom';
import type { OptionalTaxFlags } from './SidejobPayrollPanel.js';
import { api, isTauriDesktop, type AiConfig, type Health, type RulePackMeta } from '../api.js';

const PROVIDERS: ReadonlyArray<{ value: AiConfig['provider']; label: string; hint: string }> = [
  { value: 'none', label: '無効(既定)', hint: 'AI補助を使わない。全機能はこのままで動きます。' },
  { value: 'ollama', label: 'Ollama(ローカル)', hint: 'http://127.0.0.1:11434 等のローカルLLM。' },
  { value: 'lmstudio', label: 'LM Studio(ローカル)', hint: 'ローカルのOpenAI互換サーバ。' },
  { value: 'gemini_flash', label: 'Gemini Flash(無料枠)', hint: '唯一許可されるクラウド。任意・無料枠のみ。' },
];

export function SettingsPage() {
  const [cfg, setCfg] = useState<AiConfig | null>(null);
  const [saved, setSaved] = useState(false);

  useEffect(() => {
    api.get<AiConfig>('/api/settings/ai').then(setCfg).catch(() => setCfg({ enabled: false, provider: 'none' }));
  }, []);

  if (!cfg) return <p>読み込み中…</p>;

  const save = async () => {
    const next = await api.put<AiConfig>('/api/settings/ai', cfg);
    setCfg(next);
    setSaved(true);
    setTimeout(() => setSaved(false), 2000);
  };

  return (
    <div>
      <h1>設定</h1>
      {isTauriDesktop() && <ClosingPolicyPanel />}
      {isTauriDesktop() && <StartupNotificationPanel />}
      <section className="card">
        <h2>AI補助(任意)</h2>
        <p className="lead">
          AIは任意機能です。<b>無効でも全機能が使えます。</b>
          クラウドLLMは使いません(例外: Gemini Flash 無料枠のみ)。ローカルLLMは推奨です。
        </p>

        <label className="field">
          <span>有効化</span>
          <input
            type="checkbox"
            checked={cfg.enabled}
            onChange={(e) => setCfg({ ...cfg, enabled: e.target.checked })}
          />
        </label>

        <label className="field">
          <span>プロバイダ</span>
          <select value={cfg.provider} onChange={(e) => setCfg({ ...cfg, provider: e.target.value as AiConfig['provider'] })}>
            {PROVIDERS.map((p) => (
              <option key={p.value} value={p.value}>{p.label}</option>
            ))}
          </select>
        </label>
        <p className="hint">{PROVIDERS.find((p) => p.value === cfg.provider)?.hint}</p>

        {(cfg.provider === 'ollama' || cfg.provider === 'lmstudio') && (
          <label className="field">
            <span>エンドポイント</span>
            <input
              type="text"
              placeholder="http://127.0.0.1:11434"
              value={cfg.endpoint ?? ''}
              onChange={(e) => setCfg({ ...cfg, endpoint: e.target.value })}
            />
          </label>
        )}

        <button className="btn primary" onClick={() => void save()}>保存</button>
        {saved && <span className="saved">保存しました</span>}
      </section>
      {isTauriDesktop() && <OptionalTaxSettings />}
      <SystemStatusPanel />
    </div>
  );
}

function SystemStatusPanel() {
  const desktop = isTauriDesktop();
  const [health, setHealth] = useState<Health | null>(null);
  const [packYears, setPackYears] = useState<string>('確認中…');
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api
      .get<Health>('/api/health')
      .then(setHealth)
      .catch((e: unknown) => setError(String(e)));
    if (desktop) {
      api
        .get<RulePackMeta[]>('/api/rule-packs')
        .then((packs) => {
          const years = [...new Set(packs.filter((p) => p.isActive).map((p) => p.fiscalYear))];
          setPackYears(years.sort((a, b) => a - b).join('、') || '未登録');
        })
        .catch(() => setPackYears('取得できません'));
    }
  }, [desktop]);

  return (
    <section className="card">
      <h2>稼働状況（システム情報）</h2>
      {error && <p className="error" role="alert">稼働状況を取得できません。{error}</p>}
      {health ? (
        <ul className="kv">
          <li><span>状態</span><b>{health.status}</b></li>
          <li><span>オフライン動作</span><b>{health.offline ? 'はい' : 'いいえ'}</b></li>
          <li><span>適用済みマイグレーション</span><b>{health.migrations}</b></li>
          {desktop && <li><span>有効なルールパック年度</span><b>{packYears}</b></li>}
        </ul>
      ) : (
        !error && <p className="muted">確認中…</p>
      )}
    </section>
  );
}

function StartupNotificationPanel() {
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);

  useEffect(() => {
    api.get<{ enabled: boolean }>('/api/settings/startup-notification')
      .then(({ enabled }) => setEnabled(enabled))
      .catch(() => setError('起動時通知の設定を読み込めませんでした。'));
  }, []);

  async function update(enabled: boolean) {
    setPending(true);
    setError('');
    setSaved(false);
    try {
      const updated = await api.put<{ enabled: boolean }>('/api/settings/startup-notification', { enabled });
      setEnabled(updated.enabled);
      setSaved(true);
    } catch {
      setError('起動時通知の設定を保存できませんでした。');
    } finally {
      setPending(false);
    }
  }

  return (
    <section className="card">
      <h2>起動時通知</h2>
      <label className="field">
        <span>期限のOS通知</span>
        <input type="checkbox" checked={enabled === true} disabled={enabled === null || pending}
          onChange={(e) => void update(e.target.checked)} />
      </label>
      <p className="lead">期限間近または超過があるとき、起動時に1日1回通知します。</p>
      {saved && <p className="saved" role="status">保存しました</p>}
      {error && <p className="error" role="alert">{error}</p>}
    </section>
  );
}

function OptionalTaxSettings() {
  const [profile, setProfile] = useState<OptionalTaxFlags | null>(null);
  const [loading, setLoading] = useState(true);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState(false);
  useEffect(() => {
    let active = true;
    void api.get<OptionalTaxFlags[]>('/api/profile').then((profiles) => {
      if (active) setProfile(profiles[0] ?? null);
    }).catch(() => { if (active) setError('事業プロフィールを読み込めませんでした。'); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, []);
  return <section className="card">
    <h2>副業・専従者給与</h2>
    {loading && <p role="status">読み込み中…</p>}
    {error && <p role="alert">{error}</p>}
    {saved && <p role="status">設定を保存しました。</p>}
    {!loading && !profile && !error && <p><Link to="/profile">事業プロフィールを登録</Link>すると設定できます。</p>}
    {profile && <form onSubmit={(event) => {
      event.preventDefault(); setBusy(true); setError(''); setSaved(false);
      void api.put<OptionalTaxFlags>('/api/profile/' + profile.id, {
        sideJobEnabled: profile.sideJobEnabled, payrollEnabled: profile.payrollEnabled,
      }).then((next) => { setProfile(next); setSaved(true); })
        .catch(() => setError('設定を保存できませんでした。')).finally(() => setBusy(false));
    }}>
      <fieldset className="form-grid" disabled={busy}>
        <label><input type="checkbox" checked={profile.sideJobEnabled} onChange={(event) => {
          setSaved(false); setProfile({ ...profile, sideJobEnabled: event.target.checked });
        }} /> 副業・給与所得を有効にする</label>
        <label><input type="checkbox" checked={profile.payrollEnabled} onChange={(event) => {
          setSaved(false); setProfile({ ...profile, payrollEnabled: event.target.checked });
        }} /> 専従者・給与支払を有効にする</label>
      </fieldset>
      <button className="btn primary" disabled={busy}>副業・給与設定を保存</button>
    </form>}
  </section>;
}

type Mode = 'soft' | 'hard';
const policyPath = '/api/settings/closing-policy';

export function ClosingPolicyPanel() {
  const [mode, setMode] = useState<Mode>();
  const [saved, setSaved] = useState<Mode>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let active = true;
    api.get<{monthDefaultMode: Mode}>(policyPath).then(data => {
      if (active) { setMode(data.monthDefaultMode); setSaved(data.monthDefaultMode); }
    }).catch(e => { if (active) setError(toJapaneseError(e)); });
    return () => { active = false; };
  }, []);
  async function save() {
    setBusy(true); setError('');
    try {
      const data = await api.put<{monthDefaultMode: Mode}>(policyPath, { monthDefaultMode: mode });
      setSaved(data.monthDefaultMode); setMode(data.monthDefaultMode);
    } catch (e) { setError(toJapaneseError(e)); }
    finally { setBusy(false); }
  }
  return <section className="card">
    <h2>月次締めの既定モード</h2>
    <p>締め時にモードを指定しない場合に適用します。年次締めはハードロックが既定です。</p>
    {error && <p role="alert">{error}</p>}
    {!mode && !error && <p role="status">読み込み中…</p>}
    <fieldset disabled={!mode || busy} className="ledger-fields">
      <legend>月次の編集制限</legend>
      <label><input type="radio" name="monthDefaultMode" value="soft" checked={mode==='soft'} onChange={()=>setMode('soft')} />ソフト（理由を記録して変更可）</label>
      <label><input type="radio" name="monthDefaultMode" value="hard" checked={mode==='hard'} onChange={()=>setMode('hard')} />ハードロック（解除まで変更不可）</label>
      <button className="btn primary" disabled={mode===saved} onClick={()=>void save()}>{busy ? '保存中…' : '既定モードを保存'}</button>
    </fieldset>
    {saved && <p role="status">現在の設定　{saved==='hard' ? 'ハードロック' : 'ソフト'}</p>}
  </section>;
}
