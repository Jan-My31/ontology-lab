// Copyright (c) 2026 ObjectStack. Licensed under the Apache-2.0 license.

import { defineTranslationBundle } from '@objectstack/spec/system';
import { zhHans } from './zh-Hans.translation.js';

/**
 * Starter translation bundle — one file per platform locale
 * (`PLATFORM_LOCALE_TAGS`), in the table's order. `zh-Hans` is the write tag
 * for Simplified Chinese; `zh-CN` is only read as an alias of it.
 */
export const StarterTranslationBundle = defineTranslationBundle({
  'zh-Hans': zhHans,
});
