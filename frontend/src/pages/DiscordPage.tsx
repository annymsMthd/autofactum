import {useCallback, useEffect, useState} from 'react';
import {Link} from 'react-router-dom';
import {api, jsonRequest} from '../api/client';
import type {
  Destination,
  DiscordSettings,
  Human,
  IdentityLink,
  Interaction,
  ReactionWatch
} from '../api/types';

type HumansResponse = {humans: Human[]};
type LinksResponse = {links: IdentityLink[]};
type WatchesResponse = {watches: ReactionWatch[]};
type InteractionsResponse = {interactions: Interaction[]};

function Status({value}: {value: string}) {
  return <span className={`badge ${value}`}>{value}</span>;
}

export function DiscordPage() {
  const [connection, setConnection] = useState('production');
  const [settings, setSettings] = useState<DiscordSettings>({
    status: 'not_configured',
    destinations: []
  });
  const [token, setToken] = useState('');
  const [destinations, setDestinations] = useState<Destination[]>([{guildId: '', channelId: ''}]);
  const [humans, setHumans] = useState<Human[]>([]);
  const [links, setLinks] = useState<IdentityLink[]>([]);
  const [watches, setWatches] = useState<ReactionWatch[]>([]);
  const [interactions, setInteractions] = useState<Interaction[]>([]);
  const [error, setError] = useState('');
  const [lineage, setLineage] = useState<unknown[]>([]);

  const showError = useCallback(
    (value: unknown) => setError(value instanceof Error ? value.message : 'Unexpected error'),
    []
  );
  const encoded = encodeURIComponent(connection.trim() || 'production');
  const loadConnection = useCallback(async () => {
    const next = await api<DiscordSettings>(`/v1/discord/connections/${encoded}`);
    setSettings(next);
    setDestinations(next.destinations.length ? next.destinations : [{guildId: '', channelId: ''}]);
  }, [encoded]);
  const loadTrust = useCallback(async () => {
    const [humanData, linkData, watchData, interactionData] = await Promise.all([
      api<HumansResponse>('/v1/discord/humans'),
      api<LinksResponse>('/v1/discord/identity-links'),
      api<WatchesResponse>('/v1/discord/reaction-watches'),
      api<InteractionsResponse>('/v1/discord/interactions')
    ]);
    setHumans(humanData.humans);
    setLinks(linkData.links);
    setWatches(watchData.watches);
    setInteractions(interactionData.interactions);
  }, []);
  useEffect(() => {
    void Promise.all([loadConnection(), loadTrust()]).catch(showError);
  }, [loadConnection, loadTrust, showError]);

  async function save(rotate: boolean) {
    if (!token) throw new Error('Bot token is required.');
    await api(
      `/v1/discord/connections/${encoded}${rotate ? '/rotate' : ''}`,
      jsonRequest(rotate ? 'POST' : 'PUT', {bot_token: token, destinations})
    );
    setToken('');
    await loadConnection();
  }
  async function createHuman(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const displayName = String(form.get('displayName') ?? '').trim();
    if (!displayName) throw new Error('Human display name is required.');
    await api('/v1/discord/humans', jsonRequest('POST', {displayName}));
    event.currentTarget.reset();
    await loadTrust();
  }
  async function linkHuman(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const humanId = String(form.get('humanId') ?? '');
    const userId = String(form.get('userId') ?? '').trim();
    const guildId = String(form.get('guildId') ?? '').trim();
    if (!humanId || !userId || !guildId)
      throw new Error('Human, Discord user ID, and guild ID are required.');
    await api(
      `/v1/discord/humans/${encodeURIComponent(humanId)}/discord/${encodeURIComponent(userId)}`,
      jsonRequest('PUT', {connection, guildId})
    );
    event.currentTarget.reset();
    await loadTrust();
  }
  async function createWatch(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const body = {
      connection,
      guildId: String(form.get('guildId') ?? '').trim(),
      channelId: String(form.get('channelId') ?? '').trim(),
      threadId: String(form.get('threadId') ?? '').trim() || undefined,
      messageId: String(form.get('messageId') ?? '').trim()
    };
    if (!body.guildId || !body.channelId || !body.messageId)
      throw new Error('Guild, channel, and message IDs are required.');
    await api('/v1/discord/reaction-watches', jsonRequest('POST', body));
    event.currentTarget.reset();
    await loadTrust();
  }
  const safe = (action: () => Promise<void>) => () => action().catch(showError);
  const updateDestination = (index: number, key: keyof Destination, value: string) =>
    setDestinations((current) =>
      current.map((item, itemIndex) =>
        itemIndex === index ? ({...item, [key]: value || undefined} as Destination) : item
      )
    );

  return (
    <>
      <header>
        <div>
          <p className="eyebrow">Autofactum / Settings</p>
          <h1>Discord</h1>
        </div>
        <nav>
          <Link to="/">← Factory Floor</Link>
        </nav>
      </header>
      {error ? (
        <div className="error-banner" role="alert">
          <span>{error}</span>
          <button type="button" onClick={() => setError('')}>
            Dismiss
          </button>
        </div>
      ) : null}
      <main className="settings-page">
        <section>
          <h2>Connection</h2>
          <div className="content">
            <div className="row">
              <label>
                Connection
                <input
                  value={connection}
                  onChange={(event) => setConnection(event.target.value)}
                  autoComplete="off"
                />
              </label>
              <Status value={settings.status} />
            </div>
            {settings.application_id ? (
              <p className="mono">Bot application {settings.application_id}</p>
            ) : null}
            <label>
              Bot token
              <input
                type="password"
                value={token}
                onChange={(event) => setToken(event.target.value)}
                autoComplete="new-password"
              />
            </label>
            <fieldset>
              <legend>Allowed destinations</legend>
              {destinations.map((destination, index) => (
                <div className="destination" key={index}>
                  <label>
                    Guild ID
                    <input
                      inputMode="numeric"
                      value={destination.guildId}
                      onChange={(event) => updateDestination(index, 'guildId', event.target.value)}
                    />
                  </label>
                  <label>
                    Channel ID
                    <input
                      inputMode="numeric"
                      value={destination.channelId}
                      onChange={(event) =>
                        updateDestination(index, 'channelId', event.target.value)
                      }
                    />
                  </label>
                  <label>
                    Thread ID (optional)
                    <input
                      inputMode="numeric"
                      value={destination.threadId ?? ''}
                      onChange={(event) => updateDestination(index, 'threadId', event.target.value)}
                    />
                  </label>
                  <button
                    type="button"
                    onClick={() =>
                      setDestinations((current) =>
                        current.filter((_, itemIndex) => itemIndex !== index)
                      )
                    }
                  >
                    Remove
                  </button>
                </div>
              ))}
              <button
                type="button"
                onClick={() =>
                  setDestinations((current) => [...current, {guildId: '', channelId: ''}])
                }
              >
                Add destination
              </button>
            </fieldset>
            <div className="button-row">
              <button className="approve" type="button" onClick={safe(() => save(false))}>
                Verify and connect
              </button>
              <button type="button" onClick={safe(() => save(true))}>
                Verify and rotate
              </button>
              <button
                className="reject"
                type="button"
                onClick={safe(async () => {
                  if (
                    window.confirm(
                      'Disconnect this Discord connection? Historical lineage remains.'
                    )
                  ) {
                    await api(`/v1/discord/connections/${encoded}`, {method: 'DELETE'});
                    await loadConnection();
                  }
                })}
              >
                Disconnect
              </button>
            </div>
          </div>
        </section>
        <section>
          <h2>Trusted humans</h2>
          <div className="content">
            <p className="muted">
              Identity is verified from Discord guild membership. Bot and system accounts are
              rejected.
            </p>
            <form
              className="inline-form"
              onSubmit={(event) => void createHuman(event).catch(showError)}
            >
              <label>
                Human display name
                <input name="displayName" />
              </label>
              <button type="submit">Create human</button>
            </form>
            <form
              className="inline-form"
              onSubmit={(event) => void linkHuman(event).catch(showError)}
            >
              <label>
                Human
                <select name="humanId">
                  {humans.map((human) => (
                    <option key={human.id} value={human.id}>
                      {human.display_name}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                Discord user ID
                <input name="userId" inputMode="numeric" />
              </label>
              <label>
                Guild ID
                <input
                  name="guildId"
                  inputMode="numeric"
                  defaultValue={destinations[0]?.guildId ?? ''}
                />
              </label>
              <button type="submit">Verify and link</button>
            </form>
            <div className="cards">
              {links.length ? (
                links.map((link) => (
                  <article className="card" key={`${link.human_identity_id}-${link.user_id}`}>
                    <div className="row">
                      <strong>
                        {humans.find((human) => human.id === link.human_identity_id)
                          ?.display_name ?? link.human_identity_id}
                      </strong>
                      <Status value={link.lifecycle_state} />
                    </div>
                    <p className="mono">
                      Discord user {link.user_id} · guild {link.guild_id ?? 'unknown'}
                    </p>
                    <div className="button-row">
                      <button
                        type="button"
                        onClick={safe(async () => {
                          await api(
                            `/v1/discord/humans/${encodeURIComponent(link.human_identity_id)}/discord/${encodeURIComponent(link.user_id)}/reverify`,
                            jsonRequest('POST', {connection, guildId: link.guild_id})
                          );
                          await loadTrust();
                        })}
                      >
                        Reverify
                      </button>
                      <button
                        className="reject"
                        type="button"
                        onClick={safe(async () => {
                          if (window.confirm('Revoke this trusted Discord identity link?')) {
                            await api(
                              `/v1/discord/humans/${encodeURIComponent(link.human_identity_id)}/discord/${encodeURIComponent(link.user_id)}`,
                              {method: 'DELETE'}
                            );
                            await loadTrust();
                          }
                        })}
                      >
                        Revoke
                      </button>
                    </div>
                  </article>
                ))
              ) : (
                <p className="empty">No linked identities.</p>
              )}
            </div>
          </div>
        </section>
        <section>
          <h2>Reaction watches</h2>
          <div className="content">
            <form
              className="inline-form"
              onSubmit={(event) => void createWatch(event).catch(showError)}
            >
              <label>
                Guild ID
                <input
                  name="guildId"
                  inputMode="numeric"
                  defaultValue={destinations[0]?.guildId ?? ''}
                />
              </label>
              <label>
                Channel ID
                <input
                  name="channelId"
                  inputMode="numeric"
                  defaultValue={destinations[0]?.channelId ?? ''}
                />
              </label>
              <label>
                Thread ID
                <input name="threadId" inputMode="numeric" />
              </label>
              <label>
                Message ID
                <input name="messageId" inputMode="numeric" />
              </label>
              <button type="submit">Watch message</button>
            </form>
            <div className="cards">
              {watches.length ? (
                watches.map((watch, index) => (
                  <article
                    className="card"
                    key={watch.id ?? `${watch.provider_message_id}-${index}`}
                  >
                    <div className="row">
                      <strong>Message {watch.provider_message_id}</strong>
                      <Status value={watch.status} />
                    </div>
                    <p className="mono">
                      Connection {watch.connection_id} · channel {watch.destination.channelId}
                    </p>
                  </article>
                ))
              ) : (
                <p className="empty">No reaction watches.</p>
              )}
            </div>
          </div>
        </section>
        <section>
          <h2>Recent interactions</h2>
          <div className="content">
            <button type="button" onClick={safe(loadTrust)}>
              Refresh
            </button>
            <div className="cards">
              {interactions.length ? (
                interactions.map((item, index) => (
                  <article
                    className="card"
                    key={`${item.provider_message_id}-${item.provider_subject}-${index}`}
                  >
                    <div className="row">
                      <strong>
                        {item.emoji} · user {item.provider_subject}
                      </strong>
                      <Status value={item.trusted ? 'trusted' : 'untrusted'} />
                    </div>
                    <p className="mono">
                      Message {item.provider_message_id} · {item.outcome}
                    </p>
                    <p>
                      {item.human_identity_id
                        ? `Human identity ${item.human_identity_id}`
                        : 'No trusted human identity'}
                    </p>
                  </article>
                ))
              ) : (
                <p className="empty">No interactions recorded.</p>
              )}
            </div>
          </div>
        </section>
        <section>
          <h2>Delivery lineage</h2>
          <div className="content">
            <form
              className="inline-form"
              onSubmit={(event) => {
                event.preventDefault();
                const run = String(new FormData(event.currentTarget).get('run') ?? '').trim();
                void api<{deliveries: unknown[]}>(`/v1/runs/${encodeURIComponent(run)}/deliveries`)
                  .then((data) => setLineage(data.deliveries))
                  .catch(showError);
              }}
            >
              <label>
                Run UUID
                <input name="run" autoComplete="off" />
              </label>
              <button type="submit">Load lineage</button>
            </form>
            {lineage.length ? (
              lineage.map((item, index) => <pre key={index}>{JSON.stringify(item, null, 2)}</pre>)
            ) : (
              <p className="empty">No run selected or no deliveries recorded.</p>
            )}
          </div>
        </section>
      </main>
    </>
  );
}
