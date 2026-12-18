import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { join } from 'node:path';
import { createElement as h } from 'react';
import { renderToStaticMarkup as html } from 'react-dom/server';
import { StaticRouter } from 'react-router-dom/server';
import { api } from '../src/api.js';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AgingChart, CashflowChart, MonthlyTrendChart } from '../src/components/Charts.js';
import { WORKSPACES } from '../src/lib/workspaces.js';
import { alertTargetLink } from '../src/lib/agenda.js';
import { Followups, contactRequest } from '../src/pages/ArAgingPage.js';
import { CashEditor, fixedCostBody } from '../src/pages/CashflowPage.js';
import { PromotionForm, Sources } from '../src/pages/ExpensesPage.js';
import { ClosingPolicyPanel } from '../src/pages/SettingsPage.js';
import { ExpenseProposal, expenseResolution } from '../src/pages/SubcontractorsPage.js';

const root = fileURLToPath(new URL('../src/', import.meta.url));
const source = (page: string) => readFileSync(join(root, 'pages', page+'Page.tsx'), 'utf8');
const noop = () => {};
afterEach(() => { vi.restoreAllMocks(); });
const month = '2026-12';
const trend = { month, orderCount: 1, expenseCount: 1, salesTaxIncluded: 900, expenseTaxIncluded: 1200, net: -300 };
function chart(markup: string) {
  expect(markup).toMatch(/<svg[^>]*aria-label=/);
  expect(markup).toContain('<table');
  expect(markup).toContain('<a href=');
  expect(markup).not.toMatch(/NaN|Infinity|style=/);
}

describe('Wave 13 帳面のグラフと数値表', () => {
  it('12か月の収支を月次分析と各明細へつなぎ、赤字の符号を保つ', () => {
    const months = Array.from({length: 12}, (_,i) => ({...trend, month: '2026-'+String(i+1).padStart(2,'0')}));
    const markup = html(h(MonthlyTrendChart, {months}));
    chart(markup);
    expect(markup.match(/scope="row"/g)).toHaveLength(12);
    expect(markup).toContain('<pattern');
    expect(markup).toContain('−¥300');
    for (const page of ['dashboard','sales','expenses']) expect(markup).toContain('/'+page+'?month='+month);
  });
  it('登録済みの0円と未登録を区別する', () => {
    const markup = html(h(MonthlyTrendChart, {months: [{...trend, salesTaxIncluded: 0, expenseTaxIncluded: 0, expenseCount: 0, net: 0}]}));
    chart(markup);
    expect(markup).toContain('未登録');
    expect(markup).toContain('¥0');
  });
  it('売掛金の区分を積み上げ、90+ をエンコードして絞り込む', () => {
    const markup = html(h(AgingChart, {buckets: [{label: '0-30', amount: 800, count: 1}, {label: '90+', amount: 200, count: 1}],
      total: {count: 2, amount: 1000}}));
    chart(markup);
    expect(markup).toContain('width="576"');
    expect(markup).toContain('bucket=90%2B');
    expect(markup).toContain('¥1,000');
  });
  it('実績と予測を別軸で表示し、過去月の残高を補完しない', () => {
    const markup = html(h(CashflowChart, {
      history: [{month, partial: true, net: -100, inflow: 100, outflow: 200}],
      months: [{month: '2026-11', closingBalance: null}, {month, closingBalance: 12345}], safetyBufferAmount: 5000,
    }));
    chart(markup);
    expect(markup.match(/<polyline/g)).toHaveLength(2);
    expect(markup.match(/stroke-dasharray/g)).toHaveLength(2);
    for (const label of ['途中','−¥100','¥12,345','¥5,000','/cashflow?month=2026-12']) expect(markup).toContain(label);
    expect(markup).not.toContain('/cashflow?month=2026-11');
    expect(markup).toContain('id="balance-2026-11"');
  });
  it('空の系列は該当なしと表示する', () => {
    for (const view of [h(MonthlyTrendChart,{months:[]}), h(AgingChart,{buckets:[],total:{amount:0,count:0}}),
      h(CashflowChart,{history:[],months:[],safetyBufferAmount:0})]) {
      expect(html(view)).toContain('該当なし');
      expect(html(view)).not.toContain('<svg');
    }
  });
});

describe('Wave 13 業務画面', () => {
  it('重複候補がある場合は手動選択まで確定を無効化し、総額と差引を区別する', () => {
    const proposal = {orderId: 1, orderNo: 'TEST-1', previewDigest: 'synthetic', withholdingTax: 10210, netPayable: 99790,
      draft: {vendor:'合成外注先', spentAt:'2026-12-01',category:'外注費',amountTaxIncluded:110000},
      duplicateCandidates:[{expenseId: 3, spentAt:'2026-12-01',vendor:null,amountTaxIncluded:99790,matchedAmount:'net'}]};
    expect(expenseResolution(proposal, '')).toBeNull();
    expect(expenseResolution(proposal, '4')).toBeNull();
    expect(expenseResolution(proposal, '3')).toEqual({
      resolution: 'link_existing', expenseId: 3, previewDigest: 'synthetic', confirm: true,
    });
    expect(expenseResolution(proposal, 'create')).toEqual({
      resolution: 'create', acknowledgeDuplicates: true, previewDigest: 'synthetic', confirm: true,
    });
    const markup = html(h(ExpenseProposal,{proposal,close:noop,done:noop}));
    for (const label of ['重複候補','110,000円','99,790円','源泉税控除後','新規計上']) expect(markup).toContain(label);
    expect(markup).toMatch(/<button[^>]+disabled[^>]*>計上方法を選択/);
    expect(markup).not.toContain('checked=');
    const clean = html(h(ExpenseProposal,{proposal:{...proposal,duplicateCandidates:[]},close:noop,done:noop}));
    expect(clean).toContain('税込総額で新規計上');
    expect(clean).not.toContain('重複候補');
    for (const key of ['expense-proposal/confirm','link_existing','acknowledgeDuplicates','previewDigest']) expect(source('Subcontractors')).toContain(key);
  });
  it('次回の解除は null を送信し、更新時は注文IDを送らない', async () => {
    const post = vi.spyOn(api,'post').mockResolvedValue({});
    const put = vi.spyOn(api,'put').mockResolvedValue({});
    const form = new FormData();
    form.set('contactedOn','2026-12-10');
    form.set('channel','phone');
    form.set('outcome','promised');
    form.set('nextFollowUpOn','2026-12-09');
    expect(() => contactRequest(form,7)).toThrow('連絡日以降');
    expect(post).not.toHaveBeenCalled();
    form.set('nextFollowUpOn','2026-12-10');
    await contactRequest(form,7);
    expect(post).toHaveBeenCalledWith('/api/ar-followups', { ...Object.fromEntries(form),orderId:7 });
    form.set('nextFollowUpOn','');
    await contactRequest(form,7,8);
    expect(put).toHaveBeenCalledWith('/api/ar-followups/8', { ...Object.fromEntries(form),nextFollowUpOn:null });
  });
  it('ホームから注文に移動し、文面・連絡結果・次回日を表示する', () => {
    const alert = {kind:'ar_followup_due', severity:'overdue' as const, title:'合成注文'};
    expect(alertTargetLink({...alert,ref:{orderId:7,followupId:8}})).toBe('/dashboard?orderId=7');
    expect(alertTargetLink({...alert,ref:{orderId:'-1'}})).toBe('/dashboard?missing=1');
    const markup = html(h(StaticRouter, {location:'/dashboard?orderId=7'}, h(Followups, {changed:noop,
      order:{id:7,orderNo:'TEST-7',orderedAt:'2026-10-01',customerName:'合成顧客',amount:1200,
        daysOutstanding:70,bucket:'61-90',paymentStatus:'unpaid',followupCount:0,lastContactedOn:null,nextFollowUpOn:null}})));
    for (const text of ['orderId-7','TEST-7','¥1,200','文面をコピー','文面を印刷','次回フォロー日','連絡日','入金約束']) expect(markup).toContain(text);
    for (const key of ['/api/ar-followups','api.post','api.put','api.del','printCurrentView','clipboard.writeText']) expect(source('ArAging')).toContain(key);
    expect(source('Home')).toContain('ar_followup_due');
  });
  it('昇格の出典・確認日・免責と、定額法に必要な耐用年数を表示する', () => {
    const guidance = html(h(Sources, {data:{sourceIds:['S18'],sourcesCheckedOn:'2026-12-01',disclaimer:'最終判断は専門家にご確認ください。'}}));
    for (const label of ['S18','確認日','2026-12-01','最終判断']) expect(guidance).toContain(label);
    const form = html(h(PromotionForm, {busy:false,save:async()=>{},candidate:{expenseId:3,spentAt:'2026-12-01',
      vendor:null,purpose:'合成備品',category:'備品',amountTaxIncluded:500000,defaultMethod:'straight_line',
      options:[{method:'straight_line',available:true},{method:'lump_sum_3y',available:false}]}}));
    for (const label of ['EXP-3','合成備品','耐用年数','固定資産に昇格','対象外']) expect(form).toContain(label);
    expect(source('Expenses')).toContain('/api/fixed-assets/promotion-candidates?year=');
    expect(source('Expenses')).toContain('/asset-promotion');
  });
  it('固定費の整数・月末・期間を検証し、空の口座と終了月を null にする', () => {
    const form = {name:'合成家賃',category:'地代家賃',amount:'80000',dayOfMonth:'31',startMonth:month,
      endMonth:'',cashAccountId:'',isActive:true,note:''};
    expect(fixedCostBody(form)).toEqual({...form,amount:80000,dayOfMonth:31,cashAccountId:null,endMonth:null});
    for (const patch of [{amount:'0'},{amount:'1.2'},{dayOfMonth:'32'},{endMonth:'2026-11'}]) {
      expect(() => fixedCostBody({...form,...patch})).toThrow();
    }
  });
  it('固定費編集で月末指定と終了月なし、停止中の状態を保持する', () => {
    const markup = html(h(CashEditor, {accounts:[],busy:false,change:noop,save:noop,cancel:noop,
      edit:{kind:'fixed-costs',id:2,form:{name:'合成家賃',category:'家賃',amount:'80000',dayOfMonth:'31',startMonth:month,endMonth:'',isActive:false,cashAccountId:'',note:''}}}));
    for (const label of ['固定費見込みの編集','合成家賃','80000','value="31"','終了月','有効']) expect(markup).toContain(label);
    expect(markup).not.toContain('checked=');
    for (const key of ['/api/cashflow/fixed-costs','api.post','api.put','api.del','/api/cashflow/history']) expect(source('Cashflow')).toContain(key);
  });
  it('月次だけに soft / hard を提示し、読込前の更新を禁止する', () => {
    const markup = html(h(ClosingPolicyPanel));
    expect(markup).toContain('<fieldset disabled');
    expect(markup).toContain('value="soft"');
    expect(markup).toContain('value="hard"');
    expect(markup).toContain('年次締めはハードロック');
    expect(source('Settings')).toContain('/api/settings/closing-policy');
    expect(source('Settings')).toContain('policyPath, { monthDefaultMode: mode }');
  });
});

describe('Wave 13 静的制約', () => {
  it('src 配下の全ファイルでインラインスタイルとネイティブ確認を禁止する', () => {
    function inspect(dir: string) {
      for (const entry of readdirSync(dir, {withFileTypes:true})) {
        const path = join(dir,entry.name);
        if (entry.isDirectory()) inspect(path);
        else {
          const text = readFileSync(path,'utf8');
          expect(text,path).not.toMatch(/style\s*=\s*\{\s*\{/);
          expect(text,path).not.toMatch(/confirm\s*\(/);
        }
      }
    }
    inspect(root);
  });
  it('サイドバーを12項目に保つ', () => expect(WORKSPACES).toHaveLength(12));
});
