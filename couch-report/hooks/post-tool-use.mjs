#!/usr/bin/env node
import { onPostToolUse, runHook } from '../scripts/lib/gate.mjs';

runHook({ deadlineMs: 5000, block: (reason) => ({ decision: 'block', reason }), handle: onPostToolUse });
