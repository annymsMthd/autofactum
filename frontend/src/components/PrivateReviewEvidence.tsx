import {useCallback, useEffect, useId, useRef, useState} from 'react';

type Catalog = {repository: string; number: number; headSha: string; names: string[]};
type Session = {controller: AbortController; request: (suffix?: string) => Promise<Response>};
type View =
  | {status: 'locked' | 'loading' | 'unavailable'}
  | {status: 'ready'; catalog: Catalog; pending?: boolean; image?: {name: string; url: string}};

const recheckMs = 15_000;

async function readCatalog(session: Session): Promise<Catalog> {
  const catalog = (await (await session.request()).json()) as Catalog;
  if (
    !/^[\w.-]+\/[\w.-]+$/.test(catalog.repository) ||
    !Number.isSafeInteger(catalog.number) ||
    catalog.number < 1 ||
    !/^[a-f0-9]{40}$/.test(catalog.headSha) ||
    !Array.isArray(catalog.names) ||
    !catalog.names.length ||
    catalog.names.length > 16 ||
    catalog.names.some((name) => typeof name !== 'string' || !name || name.length > 1024) ||
    new Set(catalog.names).size !== catalog.names.length
  ) {
    throw new Error('Invalid evidence catalog');
  }
  return catalog;
}

export function PrivateReviewEvidence({runId}: {runId: string}) {
  const input = useRef<HTMLInputElement>(null);
  const active = useRef<Session>(null);
  const timer = useRef<number>(undefined);
  const objectUrl = useRef<string>(undefined);
  const [view, setView] = useState<View>({status: 'locked'});
  const fieldId = useId();
  const headingId = useId();

  const cleanup = useCallback(() => {
    active.current?.controller.abort();
    active.current = null;
    window.clearTimeout(timer.current);
    timer.current = undefined;
    if (objectUrl.current) URL.revokeObjectURL(objectUrl.current);
    objectUrl.current = undefined;
    if (input.current) input.current.value = '';
  }, []);

  const lock = useCallback(() => {
    cleanup();
    setView({status: 'locked'});
  }, [cleanup]);

  function unlock() {
    const token = input.current?.value ?? '';
    cleanup();
    if (!/^[a-f0-9]{64}$/.test(token)) {
      setView({status: 'unavailable'});
      return;
    }
    const controller = new AbortController();
    const path = `/v1/runs/${encodeURIComponent(runId)}/review-evidence`;
    const session: Session = {
      controller,
      async request(suffix = '') {
        const response = await fetch(path + suffix, {
          headers: {Authorization: `Bearer ${token}`},
          cache: 'no-store',
          credentials: 'omit',
          mode: 'same-origin',
          redirect: 'error',
          referrerPolicy: 'no-referrer',
          signal: AbortSignal.any([controller.signal, AbortSignal.timeout(10_000)])
        });
        if (!response.ok) throw new Error('Evidence unavailable');
        return response;
      }
    };
    active.current = session;
    setView({status: 'loading'});
    void (async () => {
      try {
        const catalog = await readCatalog(session);
        if (active.current !== session) return;
        setView({status: 'ready', catalog});
        const recheck = async () => {
          try {
            const current = await readCatalog(session);
            if (
              current.repository !== catalog.repository ||
              current.number !== catalog.number ||
              current.headSha !== catalog.headSha ||
              JSON.stringify(current.names) !== JSON.stringify(catalog.names)
            ) {
              throw new Error('Evidence changed');
            }
            if (active.current === session) timer.current = window.setTimeout(recheck, recheckMs);
          } catch {
            unavailable(session);
          }
        };
        timer.current = window.setTimeout(recheck, recheckMs);
      } catch {
        unavailable(session);
      }
    })();
  }

  async function showImage(catalog: Catalog, name: string) {
    const session = active.current;
    if (!session) return;
    if (objectUrl.current) URL.revokeObjectURL(objectUrl.current);
    objectUrl.current = undefined;
    setView({status: 'ready', catalog, pending: true});
    try {
      const response = await session.request(
        `/${catalog.number}/${catalog.headSha}/${encodeURIComponent(name)}`
      );
      const mime = response.headers.get('content-type');
      if (mime !== 'image/png' && mime !== 'image/webp') throw new Error('Invalid evidence type');
      const blob = await response.blob();
      if (active.current !== session) return;
      if (!blob.size || blob.size > 5 * 1024 * 1024) throw new Error('Invalid evidence size');
      const url = URL.createObjectURL(blob);
      objectUrl.current = url;
      setView({status: 'ready', catalog, image: {name, url}});
    } catch {
      unavailable(session);
    }
  }

  function unavailable(session: Session) {
    if (active.current !== session) return;
    cleanup();
    setView({status: 'unavailable'});
  }

  useEffect(() => {
    const onVisibility = () => {
      if (document.visibilityState === 'hidden') lock();
    };
    document.addEventListener('visibilitychange', onVisibility);
    window.addEventListener('pagehide', lock);
    return () => {
      document.removeEventListener('visibilitychange', onVisibility);
      window.removeEventListener('pagehide', lock);
      cleanup();
    };
  }, [cleanup, lock]);

  return (
    <section className="private-review" aria-labelledby={headingId}>
      <h3 id={headingId}>Private review screenshots</h3>
      {view.status === 'ready' ? (
        <>
          <p>
            {view.catalog.repository}#{view.catalog.number} at{' '}
            <code className="mono">{view.catalog.headSha}</code>
          </p>
          <div className="row private-review-images">
            {view.catalog.names.map((name) => (
              <button
                type="button"
                key={name}
                disabled={view.pending}
                onClick={() => void showImage(view.catalog, name)}
              >
                View {name}
              </button>
            ))}
          </div>
          {view.pending ? <p role="status">Loading screenshot…</p> : null}
          {view.image ? (
            <img
              src={view.image.url}
              alt={view.image.name}
              onError={() => {
                if (active.current) unavailable(active.current);
              }}
            />
          ) : null}
        </>
      ) : view.status === 'loading' ? (
        <p role="status">Checking access…</p>
      ) : (
        <div>
          {view.status === 'unavailable' ? (
            <p role="status">Screenshots are unavailable for this run.</p>
          ) : null}
          <label htmlFor={fieldId}>Private review token for this run</label>
          <input
            id={fieldId}
            ref={input}
            type="password"
            autoComplete="off"
            spellCheck={false}
            onKeyDown={(event) => {
              if (event.key === 'Enter') unlock();
            }}
          />
          <button type="button" onClick={unlock}>
            Unlock screenshots
          </button>
        </div>
      )}
      {view.status === 'ready' || view.status === 'loading' ? (
        <button type="button" onClick={lock}>
          Lock screenshots
        </button>
      ) : null}
    </section>
  );
}
