export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number
  ) {
    super(message);
  }
}

export async function api<T>(path: string, options?: RequestInit): Promise<T> {
  const response = await fetch(path, options);
  const text = await response.text();
  let body: unknown = {};
  if (text) {
    try {
      body = JSON.parse(text) as unknown;
    } catch {
      body = {error: text};
    }
  }
  if (!response.ok) {
    const message =
      typeof body === 'object' && body !== null && 'error' in body && typeof body.error === 'string'
        ? body.error
        : response.statusText;
    throw new ApiError(message || `Request failed (${response.status})`, response.status);
  }
  return body as T;
}

export function jsonRequest(method: string, body?: unknown): RequestInit {
  return {
    method,
    headers: {'content-type': 'application/json'},
    ...(body === undefined ? {} : {body: JSON.stringify(body)})
  };
}

export function submitManifest(actionUrl: string, manifestValue: string): void {
  const form = document.createElement('form');
  form.method = 'post';
  form.action = actionUrl;
  const manifest = document.createElement('input');
  manifest.type = 'hidden';
  manifest.name = 'manifest';
  manifest.value = manifestValue;
  form.append(manifest);
  document.body.append(form);
  form.submit();
}
