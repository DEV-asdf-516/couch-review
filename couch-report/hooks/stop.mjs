#!/usr/bin/env node
import { onStop, runHook } from '../scripts/lib/gate.mjs';

runHook({ deadlineMs: 20000, block: (reason) => ({ decision: 'block', reason }), handle: onStop });
