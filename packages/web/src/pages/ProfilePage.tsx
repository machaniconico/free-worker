import { useQuestion } from '../components/ConfirmDialog.js';
import { useEffect, useState } from 'react';
import { api, isTauriDesktop } from '../api.js';

const TAX_METHODS = {
  exempt: '免税',
  general: '本則課税',
  simplified: '簡易課税',
  two_tenths: '2割特例',
  three_tenths: '3割特例',
} as const;
type TaxationMethod = keyof typeof TAX_METHODS;
const BUSINESS_CLASSES = ['卸売業', '小売業等', '製造業等', 'その他の事業', 'サービス業等', '不動産業'];

interface Profile {
  id?: string;
  tradeName: string;
  legalNamePublicPolicy?: string;
  businessStartDate?: string;
  taxOffice?: string;
  blueReturnEnabled?: boolean;
  invoiceRegistrationNumber?: string;
  taxationMethod?: TaxationMethod;
  invoiceRegisteredOn?: string | null;
  simplifiedBusinessClass?: number | null;
  blueDeductionTier?: number;
  businessTaxRateBps?: number;
  wasTaxableInBasePeriod?: boolean;
  basePeriodTaxableSales?: number;
}

const EMPTY: Profile = { tradeName: '' };

export function ProfilePage() {
  const ask = useQuestion();
  const desktop = isTauriDesktop();
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [form, setForm] = useState<Profile>(EMPTY);
  const [editId, setEditId] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);

  const load = () => {
    setLoading(true);
    api.get<Profile[]>('/api/profile')
      .then((data) => {
        const arr = Array.isArray(data) ? data : [data];
        setProfiles(arr.filter(Boolean));
      })
      .catch((e: unknown) => setError(String(e)))
      .finally(() => setLoading(false));
  };

  useEffect(load, []);

  const save = async () => {
    setError(null);
    if (desktop && (!Number.isSafeInteger(form.basePeriodTaxableSales ?? 0)
        || !Number.isInteger(form.businessTaxRateBps ?? 500))) {
      setError('基準期間の課税売上高と個人事業税率を整数で入力してください。');
      return;
    }
    try {
      if (editId) {
        await api.put<Profile>(`/api/profile/${editId}`, form);
      } else {
        await api.post<Profile>('/api/profile', form);
      }
      setSaved(true);
      setTimeout(() => setSaved(false), 2000);
      setForm(EMPTY);
      setEditId(null);
      load();
    } catch (e: unknown) {
      setError(String(e));
    }
  };

  const del = async (id: string) => {
    if (!await ask('削除しますか？')) return;
    try {
      await api.del(`/api/profile/${id}`);
      load();
    } catch (e: unknown) {
      setError(String(e));
    }
  };

  const startEdit = (p: Profile) => {
    setForm({ ...p });
    setEditId(p.id ?? null);
  };

  return (
    <div>
      <h1>事業プロフィール</h1>
      <p className="lead">屋号・税務情報など事業の基本情報を管理します。</p>

      {loading && <p style={{ color: 'var(--muted)' }}>読み込み中…</p>}
      {error && <p className="error">{error}</p>}

      {profiles.length > 0 && (
        <section className="card">
          <h2>登録済みプロフィール</h2>
          {profiles.map((p, i) => (
            <div key={p.id ?? i} style={{ borderBottom: '1px dashed var(--border)', paddingBottom: 12, marginBottom: 12 }}>
              <ul className="kv">
                <li><span>屋号</span><b>{p.tradeName}</b></li>
                {p.businessStartDate && <li><span>開業日</span><b>{p.businessStartDate}</b></li>}
                {p.taxOffice && <li><span>所轄税務署</span><b>{p.taxOffice}</b></li>}
                {p.invoiceRegistrationNumber && <li><span>インボイス登録番号</span><b>{p.invoiceRegistrationNumber}</b></li>}
                <li><span>青色申告</span><b>{p.blueReturnEnabled ? 'はい' : 'いいえ'}</b></li>
                {desktop && <>
                  <li><span>消費税の方式</span><b>{TAX_METHODS[p.taxationMethod ?? 'exempt']}</b></li>
                  {p.invoiceRegisteredOn && <li><span>インボイス登録日</span><b>{p.invoiceRegisteredOn}</b></li>}
                </>}
              </ul>
              <div style={{ marginTop: 8, display: 'flex', gap: 8 }}>
                <button className="btn" onClick={() => startEdit(p)}>編集</button>
                {p.id && <button className="btn" style={{ color: 'var(--danger)' }} onClick={() => void del(p.id!)}>削除</button>}
              </div>
            </div>
          ))}
        </section>
      )}

      <section className="card">
        <h2>{editId ? 'プロフィール編集' : '新規登録'}</h2>

        <label className="field">
          <span>屋号 *</span>
          <input type="text" value={form.tradeName} onChange={(e) => setForm({ ...form, tradeName: e.target.value })} placeholder="例: フリーランス田中" />
        </label>
        <label className="field">
          <span>氏名公開方針</span>
          <input type="text" value={form.legalNamePublicPolicy ?? ''} onChange={(e) => setForm({ ...form, legalNamePublicPolicy: e.target.value })} />
        </label>
        <label className="field">
          <span>開業日</span>
          <input type="text" value={form.businessStartDate ?? ''} onChange={(e) => setForm({ ...form, businessStartDate: e.target.value })} placeholder="YYYY-MM-DD" />
        </label>
        <label className="field">
          <span>所轄税務署</span>
          <input type="text" value={form.taxOffice ?? ''} onChange={(e) => setForm({ ...form, taxOffice: e.target.value })} />
        </label>
        <label className="field">
          <span>インボイス番号</span>
          <input type="text" value={form.invoiceRegistrationNumber ?? ''} onChange={(e) => setForm({ ...form, invoiceRegistrationNumber: e.target.value })} placeholder="T1234567890123" />
        </label>
        <label className="field">
          <span>青色申告</span>
          <input type="checkbox" checked={form.blueReturnEnabled ?? false} onChange={(e) => setForm({ ...form, blueReturnEnabled: e.target.checked })} />
        </label>

        {desktop && <>
          <label className="field">
            <span>消費税の課税方式</span>
            <select value={form.taxationMethod ?? 'exempt'} onChange={(event) => setForm({ ...form, taxationMethod: event.target.value as TaxationMethod })}>
              {Object.entries(TAX_METHODS).map(([value, label]) => <option key={value} value={value}>{label}</option>)}
            </select>
          </label>
          <label className="field">
            <span>インボイス登録日</span>
            <input type="date" value={form.invoiceRegisteredOn ?? ''} onChange={(event) => setForm({ ...form, invoiceRegisteredOn: event.target.value || null })} />
          </label>
          <label className="field">
            <span>簡易課税の事業区分</span>
            <select value={form.simplifiedBusinessClass ?? ''} onChange={(event) => setForm({ ...form, simplifiedBusinessClass: event.target.value ? Number(event.target.value) : null })}>
              <option value="">選択なし</option>
              {BUSINESS_CLASSES.map((label, i) => <option key={label} value={i + 1}>第{i + 1}種（{label}）</option>)}
            </select>
          </label>
          <label className="field">
            <span>青色申告特別控除の区分</span>
            <select value={form.blueDeductionTier ?? 650000} onChange={(event) => setForm({ ...form, blueDeductionTier: Number(event.target.value) })}>
              <option value={0}>控除なし</option>
              <option value={100000}>10万円</option>
              <option value={550000}>55万円</option>
              <option value={650000}>65万円</option>
            </select>
          </label>
          <label className="field">
            <span>個人事業税率（bps、500＝5%）</span>
            <input type="number" min={0} max={1000} step={1} value={form.businessTaxRateBps ?? 500} onChange={(event) => setForm({ ...form, businessTaxRateBps: Number(event.target.value) })} />
          </label>
          <label className="field">
            <span>基準期間の課税売上高（円）</span>
            <input type="number" min={0} step={1} value={form.basePeriodTaxableSales ?? 0} onChange={(event) => setForm({ ...form, basePeriodTaxableSales: Number(event.target.value) })} />
          </label>
          <label className="field">
            <span>基準期間は課税事業者だった</span>
            <input type="checkbox" checked={form.wasTaxableInBasePeriod ?? false} onChange={(event) => setForm({ ...form, wasTaxableInBasePeriod: event.target.checked })} />
          </label>
        </>}

        <div style={{ marginTop: 12, display: 'flex', gap: 8, alignItems: 'center' }}>
          <button className="btn primary" onClick={() => void save()}>{editId ? '更新' : '登録'}</button>
          {editId && (
            <button className="btn" onClick={() => { setForm(EMPTY); setEditId(null); }}>キャンセル</button>
          )}
          {saved && <span className="saved">保存しました</span>}
        </div>
      </section>
    </div>
  );
}
