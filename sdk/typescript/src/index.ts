export { createClient, type ClientOptions, type MeshuptimeClient } from "./client.js";
export {
  ProblemError,
  unwrap,
  type FetchResult,
  type FieldError,
  type Problem,
  type ProblemConflict,
} from "./errors.js";
export { paginate, type Page } from "./paginate.js";
export {
  subscribe,
  type EventKinds,
  type StreamEvent,
  type SubscribeHandlers,
  type SubscribeOptions,
  type Topic,
} from "./events.js";
export type { components, paths } from "./schema.js";

import type { components } from "./schema.js";
type Schemas = components["schemas"];

export type Monitor = Schemas["MonitorResponse"];
export type HealthEvent = Schemas["HealthEvent"];
export type HealthReloadEvent = Schemas["HealthReloadEvent"];
export type IncidentChangedEvent = Schemas["IncidentChangedEvent"];
export type IncidentsReloadEvent = Schemas["IncidentsReloadEvent"];
export type MeshMemberEvent = Schemas["MeshMemberEvent"];
export type MeshLocalEvent = Schemas["MeshLocalEvent"];
export type MonitorRemovedEvent = Schemas["MonitorRemovedEvent"];
