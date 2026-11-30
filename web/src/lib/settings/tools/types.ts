import type { JsonObject } from '../schemas';

/** State the settings editor hands to its `tools` snippet (live test, recheck, …). */
export interface ToolsContext {
  key: string;
  /** Override as it would be saved. */
  draft: JsonObject;
  /** Draft merged over the defaults. */
  merged: JsonObject;
  /** No client or server validation issues. */
  valid: boolean;
  dirty: boolean;
}
