import { afterEach, expect, it, vi } from 'vitest';
import { api } from '../src/api.js';
import { commandFor, recentPaths, scheduleSearch } from '../src/components/CommandPalette.js';
import { WORKSPACES } from '../src/lib/workspaces.js';

afterEach(() => { vi.restoreAllMocks(); vi.useRealTimers(); });
it('正規パスのみを重複なく8件保存し、詳細リンクには対象IDだけを渡す', () => {
  const paths = WORKSPACES.flatMap(w => w.tabs.map(t => t.path));
  expect(recentPaths(paths[0]!, [paths[0], '/sales', paths[1] + '?q=x', ...paths])).toEqual(paths.slice(0,8));
  expect(commandFor({type:'order',id:999,label:'test',subtitle:''}).to).toBe('/work/sales/orders?orderId=999');
  expect(commandFor({type:'expense',id:999,label:'test',subtitle:''}).to).toBe('/work/expenses/ledger?expenseId=999');
});
it('変換中は送らず、確定150ms後に検索し、遅れて届く古い結果を破棄する', async () => {
  vi.useFakeTimers();
  const publish = vi.fn();
  const fail = vi.fn();
  const response = (id: number) => ({ groups: { customer: [{type:'customer', id, label:'test', subtitle:''}] } });
  let finish!: (value: unknown) => void;
  const get = vi.spyOn(api,'get').mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
    .mockResolvedValueOnce(response(2));
  scheduleSearch('あ',true,publish,fail);
  await vi.advanceTimersByTimeAsync(200);
  const cancel = scheduleSearch('あ',false,publish,fail);
  await vi.advanceTimersByTimeAsync(149);
  expect(get).not.toHaveBeenCalled();
  await vi.advanceTimersByTimeAsync(1);
  cancel();
  scheduleSearch('あい',false,publish,fail);
  await vi.advanceTimersByTimeAsync(150);
  finish(response(1));
  await Promise.resolve();
  expect(get).toHaveBeenCalledTimes(2);
  expect(publish).toHaveBeenCalledTimes(1);
  expect(publish.mock.calls[0]?.[0][0].id).toBe('customer2');
  expect(fail).not.toHaveBeenCalled();
});
