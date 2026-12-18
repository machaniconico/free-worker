import { useEffect, useState } from 'react';
import { Link } from 'react-router-dom';
import { api, isTauriDesktop } from '../api.js';
import { AgingChart, type AgingBucket } from '../components/Charts.js';
import { useQuestion } from '../components/ConfirmDialog.js';
import { missingTarget, useAgendaFocus, useAgendaRow } from '../lib/agenda.js';
import { formatYen, todayStr, toJapaneseError, orderStatusLabel } from '../lib/format.js';

interface Order {
  id: number; orderNo: string; orderedAt: string; customerName: string | null; amount: number;
  daysOutstanding: number; bucket: string; paymentStatus: string; followupCount: number;
  lastContactedOn: string | null; nextFollowUpOn: string | null;
}
interface Report {
  orders: Order[]; buckets: AgingBucket[]; total: { amount: number; count: number }; warnings?: string[];
}
const channels = { email: 'メール', phone: '電話', chat: 'チャット', letter: '書面', in_person: '対面', other: 'その他' };
const outcomes = { no_response: '返答待ち', promised: '入金約束', partial_paid: '一部入金', disputed: '異議あり', other: 'その他' };
interface Contact {
  id: number; contactedOn: string; channel: keyof typeof channels; outcome: keyof typeof outcomes;
  nextFollowUpOn: string | null; note: string | null;
}

export function ArAgingPage() {
  const [data, setData] = useState<Report>();
  const [error, setError] = useState('');
  const [revision, refresh] = useState(0);
  useEffect(() => {
    let active = true;
    setError('');
    api.get<Report>('/api/sales/aging?asOf='+todayStr()).then(r => { if (active) setData(r); })
      .catch(e => { if (active) setError(toJapaneseError(e)); });
    return () => { active = false; };
  }, [revision]);
  const { params, row, missing } = useAgendaRow('orderId', data?.orders ?? [], !data);
  const bucket = params.get('bucket');
  const orders = data?.orders.filter(o => !bucket || o.bucket === bucket) ?? [];
  useAgendaFocus(missing ? 'aging-missing' : params.has('bucket') ? 'aging-orders' : null, !!data);
  return <section className="card">
    <div className="card-header"><h2>本日時点の売掛金エイジング（未入金）</h2>
      <Link className="btn sm" to="/sales?scope=all&status=unpaid">未入金一覧へ</Link></div>
    {error && <p role="alert">{error} <button className="btn" onClick={() => refresh(v=>v+1)}>再試行</button></p>}
    {!data && !error && <p role="status">読み込み中…</p>}
    {!!data?.warnings?.length && <p role="status">日付や返金額に不明な記録があります（警告 {data.warnings.length}件）。日付が不正な受注・入金は集計対象外です。</p>}
    {data && <>
      <AgingChart buckets={data.buckets} total={data.total} />
      <h3 id="aging-orders" tabIndex={-1}>督促候補（{bucket ? bucket+'日' : '経過日数の長い順'}）</h3>
      {bucket && <Link to="/dashboard?bucket=">全区分を表示</Link>}
      {missing && <p id="aging-missing" tabIndex={-1} role="status">{missingTarget}</p>}
      {row && isTauriDesktop() && <Followups key={row.id} order={row} changed={() => refresh(v=>v+1)} />}
      {!orders.length ? <p>該当なし</p> : <div className="table-wrap"><table className="data-table">
        <thead><tr><th>顧客 / 注文番号</th><th>発行日</th><th>経過</th><th className="num">未入金額</th><th>最終連絡</th><th>次回</th><th>操作</th></tr></thead>
        <tbody>{orders.map(o => <tr key={o.id}>
          <td>{o.customerName || '顧客名未登録'}<br />{o.orderNo}</td><td>{o.orderedAt}</td>
          <td className={o.bucket === '90+' ? 'num-negative' : ''}>{o.daysOutstanding}日</td>
          <td className="num">{formatYen(o.amount)}<br />{orderStatusLabel(o.paymentStatus)}</td>
          <td>{o.lastContactedOn ?? '未登録'}</td><td>{o.nextFollowUpOn ?? '未設定'}</td>
          <td>{isTauriDesktop() && <Link className="btn sm" to={'/dashboard?orderId='+o.id}>連絡記録（{o.followupCount}）</Link>}
            <Link className="btn sm" to={'/invoice/'+o.id}>請求書</Link></td>
        </tr>)}</tbody>
      </table></div>}
    </>}
  </section>;
}

const path = '/api/ar-followups';
export function contactRequest(form: FormData, orderId: number, contactId?: number) {
  const nextFollowUpOn = form.get('nextFollowUpOn') || null;
  if (nextFollowUpOn && String(nextFollowUpOn) < String(form.get('contactedOn'))) {
    throw new Error('次回フォロー日は連絡日以降にしてください。');
  }
  const body = { ...Object.fromEntries(form), nextFollowUpOn };
  return contactId ? api.put(path+'/'+contactId, body) : api.post(path, {...body, orderId});
}

export function Followups({ order, changed }: { order: Order; changed: () => void }) {
  const ask = useQuestion();
  const [items, setItems] = useState<Contact[]>();
  const [edit, setEdit] = useState<Contact>();
  const [revision, reload] = useState(0);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [status, setStatus] = useState('');
  const [message, setMessage] = useState((order.customerName || 'ご担当者')+' 様\n\nいつもお世話になっております。\n'+order.orderedAt+' 付のご注文（'+order.orderNo+'）について、'+formatYen(order.amount)+' のご入金を確認できておりません。\n恐れ入りますが、お支払い状況をお知らせいただけますでしょうか。\n行き違いでお支払い済みの場合はご容赦ください。');
  useEffect(() => {
    let active = true;
    api.get<{items: Contact[]}>(path+'?orderId='+order.id).then(r => { if (active) setItems(r.items); })
      .catch(e => { if (active) setError(toJapaneseError(e)); });
    return () => { active = false; };
  }, [order.id, revision]);
  async function run(work: () => Promise<unknown>, notice: string, mutate = false) {
    setBusy(true); setError(''); setStatus('');
    try {
      await work();
      setStatus(notice);
      if (mutate) { setEdit(undefined); setItems(undefined); reload(v=>v+1); changed(); }
    } catch (e) { setError(toJapaneseError(e)); }
    finally { setBusy(false); }
  }
  return <section id={'orderId-'+order.id} tabIndex={-1} className="ledger-panel">
    <h3>入金フォロー　{order.orderNo}　{formatYen(order.amount)}</h3>
    <Link to="/dashboard">閉じる</Link>
    <label className="field field-stack"><span>督促文面</span>
      <textarea rows={6} value={message} onChange={e=>setMessage(e.target.value)} /></label>
    <div className="followup-print">{message}</div>
    <div className="actions">
      <button className="btn" disabled={busy || !message.trim()} onClick={()=>void run(()=>navigator.clipboard.writeText(message),'コピーしました')}>文面をコピー</button>
      <button className="btn" disabled={busy || !message.trim()} onClick={()=>void run(api.printCurrentView,'')}>文面を印刷</button>
    </div>
    {error && <p role="alert">{error} {!items && <button className="btn" onClick={()=>{setError(''); reload(v=>v+1);}}>再試行</button>}</p>}
    {status && <p role="status">{status}</p>}
    {!items && !error && <p role="status">読み込み中…</p>}
    <form key={edit?.id ?? revision+'-new'} onSubmit={e=>{
      e.preventDefault();
      const form = new FormData(e.currentTarget);
      void run(() => contactRequest(form, order.id, edit?.id), '連絡記録を保存しました', true);
    }}>
      <fieldset disabled={busy || !items} className="ledger-fields">
        <legend>{edit ? '連絡記録を編集' : '連絡記録を追加'}</legend>
        <label>連絡日<input required type="date" name="contactedOn" defaultValue={edit?.contactedOn ?? todayStr()} /></label>
        <label>手段<select name="channel" defaultValue={edit?.channel}>{Object.entries(channels).map(([k,v])=><option key={k} value={k}>{v}</option>)}</select></label>
        <label>結果<select name="outcome" defaultValue={edit?.outcome}>{Object.entries(outcomes).map(([k,v])=><option key={k} value={k}>{v}</option>)}</select></label>
        <label>次回フォロー日（任意）<input type="date" name="nextFollowUpOn" defaultValue={edit?.nextFollowUpOn ?? ''} /></label>
        <label>メモ<input name="note" maxLength={1000} defaultValue={edit?.note ?? ''} /></label>
        <button className="btn primary">記録を保存</button>
        {edit && <button className="btn" type="button" onClick={()=>setEdit(undefined)}>取消</button>}
      </fieldset>
    </form>
    <p className="muted">最新の連絡記録の次回日をホームに表示します。空欄にすると予定を解除します。</p>
    {items?.length === 0 && <p>連絡記録は未登録です。</p>}
    {items?.map(c=><p key={c.id}>{c.contactedOn}　{channels[c.channel]}・{outcomes[c.outcome]}　次回 {c.nextFollowUpOn ?? '未設定'}　{c.note}
      <button className="btn" disabled={busy} onClick={()=>setEdit(c)}>編集</button>
      <button className="btn" disabled={busy} onClick={async()=>{if(await ask(c.contactedOn+' の連絡記録を削除しますか？')) void run(()=>api.del(path+'/'+c.id),'削除しました',true);}}>削除</button>
    </p>)}
  </section>;
}
