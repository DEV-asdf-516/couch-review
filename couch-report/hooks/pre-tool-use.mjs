#!/usr/bin/env node
import { decidePreToolUse, runHook } from '../scripts/lib/gate.mjs';

const deny = (reason) => ({ hookSpecificOutput: { hookEventName: 'PreToolUse', permissionDecision: 'deny', permissionDecisionReason: reason } });

runHook({
  deadlineMs: 20000,
  block: deny,
  handle: async (input) => {
    const { decision, reason } = await decidePreToolUse(input);
    return decision === 'deny' ? deny(reason) : null;
  },
});
