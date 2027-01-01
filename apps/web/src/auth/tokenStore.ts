// token 存储：内存 + localStorage 双写。桌面/浏览器共用；
// 桌面"安全存储"指经 WebView 隔离的 localStorage 域（设计 §4.3：同用户本机进程不在防护范围）。
const STORAGE_KEY = 'adk.tokens';

// 本地存储形状（区别于 wire::dto::TokenPair 的 accessToken/refreshToken 业务形态）
interface StoredTokenPair {
  access: string | null;
  refresh: string | null;
}

class TokenStore {
  private pair: StoredTokenPair = { access: null, refresh: null };
  private loaded = false;
  // 会话凭据清空订阅（登出 / refresh 被拒清 token）：依赖当前用户凭据的模块级缓存
  // （如附件 blob 缓存 useAttachmentBlob）据此清理，避免上一用户的字节 URL 留给下一用户。
  private sessionClearedListeners = new Set<() => void>();

  private ensureLoaded(): void {
    if (this.loaded) return;
    this.loaded = true;
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (raw) {
        const parsed = JSON.parse(raw) as Partial<StoredTokenPair>;
        this.pair = { access: parsed.access ?? null, refresh: parsed.refresh ?? null };
      }
    } catch {
      // localStorage 不可用或内容损坏：保持未登录态
    }
  }

  get accessToken(): string | null {
    this.ensureLoaded();
    return this.pair.access;
  }

  get refreshToken(): string | null {
    this.ensureLoaded();
    return this.pair.refresh;
  }

  save(access: string, refresh: string): void {
    this.pair = { access, refresh };
    this.loaded = true;
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(this.pair));
    } catch {
      // 持久化失败不阻断登录（内存态仍有效）
    }
  }

  /** 订阅「会话凭据清空」（clear()）：返回取消订阅函数。 */
  onSessionCleared(listener: () => void): () => void {
    this.sessionClearedListeners.add(listener);
    return () => {
      this.sessionClearedListeners.delete(listener);
    };
  }

  clear(): void {
    this.pair = { access: null, refresh: null };
    this.loaded = true;
    try {
      localStorage.removeItem(STORAGE_KEY);
    } catch {
      // 忽略
    }
    for (const listener of [...this.sessionClearedListeners]) listener();
  }
}

export const tokenStore = new TokenStore();
