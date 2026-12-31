import { test } from 'node:test';
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { build } from 'vite';

const bundle = await build({
  configFile: false,
  logLevel: 'silent',
  build: {
    write: false,
    lib: { entry: fileURLToPath(new URL('../src/lib/jobState.ts', import.meta.url)), formats: ['es'] }
  }
});
const code = bundle[0].output[0].code;
const { mergeJobViews } = await import('data:text/javascript;base64,' + Buffer.from(code).toString('base64'));

test('archive retains a subtitle warning when the live event is lost', () => {
  const [view] = mergeJobViews([{id:'j', state:'completed', delivery_warning:'Altyazıyı kontrol edin.'}], {});
  assert.equal(view.delivery_warning, 'Altyazıyı kontrol edin.');
});

test('a pending delivery stays protected while the failure event is shown', () => {
  const [view] = mergeJobViews([{id:'j', state:'verifying', delivery_pending:true, delivery_review:false}],
    {j:{job_id:'j',state:'failed', percent:99.5, error_message:'Vela’yı yeniden açın.'}});
  assert.equal(view.state,'failed');
  assert.equal(view.delivery_pending,true);
  assert.equal(view.percent,99.5);
  assert.equal(view.delivery_review,false);
});

test('review is available only after recovery flags the persisted job', () => {
  const [view] = mergeJobViews([{id:'j', state:'failed', delivery_pending:true, delivery_review:true}], {});
  assert.equal(view.delivery_pending,true);
  assert.equal(view.delivery_review,true);
});

test('saved completion supersedes a stale verifying event', () => {
  const [view] = mergeJobViews([{id:'j', state:'completed', progress_pct:100, output_path:'Film.mp4'}],
    {j:{job_id:'j', state:'verifying', percent:99.5}});
  assert.equal(view.state,'completed');
  assert.equal(view.percent,100);
  assert.equal(view.output_path,'Film.mp4');
});
