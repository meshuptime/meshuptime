const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

/** True for a canonical UUID string (the shape every API id has). */
export const isUuid = (s: unknown): s is string => typeof s === 'string' && UUID.test(s)

/** True when the text contains an ASCII control character (the API rejects them in names and titles). */
export const hasControl = (t: string): boolean => [...t].some((c) => c.charCodeAt(0) < 0x20 || c.charCodeAt(0) === 0x7f)
