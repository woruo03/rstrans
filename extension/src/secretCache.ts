export interface SecretStorageLike {
  get(key: string): PromiseLike<string | undefined>;
  onDidChange(listener: (e: { key: string }) => unknown): { dispose(): unknown };
}

/**
 * In-memory cache over VS Code `SecretStorage` with concurrent in-flight
 * deduplication and automatic invalidation via `SecretStorage.onDidChange`.
 *
 * Eliminates repeated OS keychain IPC round-trips during TreeView renders and
 * debounced daemon config syncs.
 */
export class SecretCache {
  private readonly cache = new Map<string, string | undefined>();
  private readonly inFlight = new Map<string, Promise<string | undefined>>();
  private readonly subscription: { dispose(): unknown };

  constructor(private readonly storage: SecretStorageLike) {
    this.subscription = storage.onDidChange((event) => {
      this.cache.delete(event.key);
      this.inFlight.delete(event.key);
    });
  }

  async get(key: string): Promise<string | undefined> {
    if (this.cache.has(key)) {
      return this.cache.get(key);
    }
    const existing = this.inFlight.get(key);
    if (existing) {
      return existing;
    }
    const promise = Promise.resolve(this.storage.get(key)).then(
      (value) => {
        this.inFlight.delete(key);
        this.cache.set(key, value);
        return value;
      },
      (err) => {
        this.inFlight.delete(key);
        throw err;
      },
    );
    this.inFlight.set(key, promise);
    return promise;
  }

  async preload(keys: Iterable<string>): Promise<void> {
    const unique = new Set<string>();
    for (const key of keys) {
      if (key && !this.cache.has(key)) {
        unique.add(key);
      }
    }
    if (unique.size === 0) {
      return;
    }
    await Promise.all(Array.from(unique, (key) => this.get(key)));
  }

  invalidate(key?: string): void {
    if (key !== undefined) {
      this.cache.delete(key);
      this.inFlight.delete(key);
    } else {
      this.cache.clear();
      this.inFlight.clear();
    }
  }

  dispose(): void {
    this.subscription.dispose();
    this.cache.clear();
    this.inFlight.clear();
  }
}
