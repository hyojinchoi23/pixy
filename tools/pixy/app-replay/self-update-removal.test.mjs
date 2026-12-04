import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { activeNames, convertCaseFile } from './rename.mjs';
import { applySelfUpdateRemoval } from './self-update-removal.mjs';

for (const id of ['edge-help', 'edge-update-help', 'edge-update-conflict']) {
  test(`derives the ADR-073 differences for ${id} from the original recording`, () => {
    const conflict = id === 'edge-update-conflict';
    const file = `${id}.${conflict ? 'stderr' : 'stdout'}`;
    const recorded = readFileSync(new URL(`../../../rust/app-cases/${file}`, import.meta.url), 'utf8');
    const renamed = convertCaseFile(id, file, recorded);
    const result = applySelfUpdateRemoval(file, renamed, activeNames);
    assert.match(result, /^(?:  |Usage: )pixy update \[source\]/m);
    const usage = conflict ? result.split('\n')[1] : result;
    assert.doesNotMatch(usage, /--self|--force|SELF_UPDATE_COMMAND|Update pixy/);
    if (id === 'edge-help') {
      assert.match(result, /^  --offline\s+Disable startup network operations/m);
    } else if (conflict) {
      assert.equal(result.split('\n')[0], recorded.split('\n')[0]);
    } else {
      assert.match(result, /^  --models\s+Refresh model catalogs only$/m);
      assert.match(result, /^  -a, --approve\s+Trust project-local files for this command$/m);
    }
    const changed = renamed.replace(/^(  |Usage: )pixy update /m, '$1unexpected update ');
    assert.throws(() => applySelfUpdateRemoval(file, changed, activeNames), /ADR-073 expected one recorded line/);
    assert.equal(applySelfUpdateRemoval('unrelated.stdout', renamed, activeNames), renamed);
  });
}
