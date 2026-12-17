/**
 * 旧URL → 正規URL の置換。
 * <Navigate replace /> は開発時の StrictMode で effect が2回走り REPLACE が重複するため、
 * React の描画の外(起動時の書き換え・router.navigate の差し替え・ルートの loader)で置換する。
 */
import {
  createPath, redirect, replace, type createBrowserRouter, type LoaderFunction, type To,
} from 'react-router-dom';
import { canonicalUrl, type CanonicalPath } from '../lib/workspaces.js';

type Router = ReturnType<typeof createBrowserRouter>;
type LegacyLoader = (to: CanonicalPath) => LoaderFunction;
type NavigateOptions = Parameters<Router['navigate']>[1];

/** 生の href からオリジンを除いた部分。react-router が落とす空の ? / # も残る。 */
function rawUrl({ location }: Window): string {
  return location.href.slice(`${location.protocol}//${location.host}`.length);
}

/** オリジンからの相対パスを WHATWG URL で解析する。別オリジンを指すもの(//host 等)は undefined。 */
function parseSameOrigin(url: string, origin: string): URL | undefined {
  try {
    const parsed = new URL(url, origin);
    return parsed.origin === origin ? parsed : undefined;
  } catch {
    return undefined;
  }
}

/** 比較用の正規化URL。エンコード済みで、空の ? / # は除く。 */
const comparableUrl = (url: URL): string => url.pathname + url.search + url.hash;

/** 書き戻し用のエンコード済みURL。href の直列化は空の ? / # を残す。 */
const writableUrl = (url: URL): string => url.href.slice(url.origin.length);

/** オブジェクト形式の遷移先を、空の ? / # を保った文字列にする(createPath は空の区切りを落とす)。 */
function joinTo({ pathname = '', search = '', hash = '' }: Exclude<To, string>): string {
  const query = search && !search.startsWith('?') ? `?${search}` : search;
  const fragment = hash && !hash.startsWith('#') ? `#${hash}` : hash;
  return pathname + query + fragment;
}

/**
 * 初回表示の置換。react-router は URL を組み直す際に空の ? / # を落とし、
 * location.search / hash にも現れないため、生の href を切り出してルーター生成前に書き換える。
 */
function replaceLegacyUrl(win: Window): void {
  const raw = rawUrl(win);
  const url = canonicalUrl(raw);
  if (url !== raw) win.history.replaceState(win.history.state, '', url);
}

/** win はブラウザー履歴を使うときに渡す。メモリルーターでは省略する(メモリ履歴は空の ? / # を表せない)。 */
export function createAppRouter(create: (legacyLoader: LegacyLoader) => Router, win?: Window): Router {
  if (win) replaceLegacyUrl(win);

  // 空の ? / # を含む遷移先。遷移が確定したら、ブラウザー履歴の URL を生の形に戻す。
  // pending はエンコード済みで空の区切りを保った URL、pendingKey はその比較用の正規化URL。
  let pending: string | undefined;
  let pendingKey: string | undefined;
  const origin = win ? `${win.location.protocol}//${win.location.host}` : undefined;
  const keepSeparators = (url: string): string => {
    const parsed = origin !== undefined && url.startsWith('/') ? parseSameOrigin(url, origin) : undefined;
    if (parsed && writableUrl(parsed) !== comparableUrl(parsed)) {
      pending = writableUrl(parsed);
      pendingKey = comparableUrl(parsed);
    }
    return url;
  };

  const router: Router = create((to) => async () => {
    // 初回の loader は create() が戻る前に呼ばれるので、router の代入を待つ。
    await null;
    // loader の request は hash を持たないため、遷移先はルーターの状態から取る。
    const target = router.state.navigation.location ?? router.state.location;
    const parsed = createPath(target);
    // 戻る / 進む ではブラウザーが既に遷移先にいるので、空の区切りを含む生の URL を使う。
    // react-router は空の ? / # を落とし、エンコードも異なり得るので、双方を正規化URLで比べる。
    const raw = win ? rawUrl(win) : undefined;
    const rawKey = raw !== undefined && origin !== undefined ? parseSameOrigin(raw, origin) : undefined;
    const targetKey = origin !== undefined ? parseSameOrigin(parsed, origin) : undefined;
    const url = raw !== undefined && rawKey && targetKey && comparableUrl(rawKey) === comparableUrl(targetKey)
      ? keepSeparators(canonicalUrl(raw))
      : to + target.search + target.hash;
    // 初回は現在の履歴を置換する。アプリ内遷移の redirect は呼び出し元の push / replace を引き継ぐ。
    return router.state.initialized ? redirect(url) : replace(url);
  });

  if (win) {
    router.subscribe(({ navigation, location }) => {
      if (pending === undefined || navigation.state !== 'idle') return;
      const url = pending;
      const key = pendingKey;
      pending = undefined;
      pendingKey = undefined;
      // ブロック等で別の場所に留まったときは書き換えない。双方をエンコード後の正規化URLで比べる。
      const current = origin !== undefined ? parseSameOrigin(createPath(location), origin) : undefined;
      if (current && comparableUrl(current) === key) win.history.replaceState(win.history.state, '', url);
    });
  }

  // 文字列の遷移先は生の suffix ごと正規URLへ書き換え、旧URLの loader を経由せずに遷移する。
  const navigate = router.navigate;
  router.navigate = ((to: To | number | null, opts?: NavigateOptions) => {
    if (typeof to === 'number') return navigate(to);
    if (to === null) return navigate(to, opts);
    // オブジェクト形式も pathname + search + hash を結合し、文字列と同じ保持・正規化処理に通す。
    pending = undefined;
    pendingKey = undefined;
    return navigate(keepSeparators(canonicalUrl(typeof to === 'string' ? to : joinTo(to))), opts);
  }) as Router['navigate'];

  return router;
}
