const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

(async () => {
  const calls = [];
  const context = {console, SimpleAdminSpaMode: true, SimpleAdmin: {Api: {smsData: async params => {
    calls.push(JSON.parse(JSON.stringify(params)));
    return {ok: true};
  }}}};
  context.window = context;
  vm.createContext(context);
  vm.runInContext(fs.readFileSync(path.join(__dirname, '../development/simpleadmin/www/js/pages/sms.js'), 'utf8'), context);
  const app = context.SimpleAdmin.Pages.sms();
  const me = {storage: 'ME', indices: [1], fingerprint: 'first', sender: '10086', text: 'sample', date: 'same'};
  const sm = {...me, storage: 'SM', fingerprint: 'second'};
  assert.notEqual(app.messageKey(me), app.messageKey(sm));
  for (const method of ['makeSMSListSignature', 'makeSMSIndexSignature', 'makeSMSMetaSignature']) {
    assert.notEqual(app[method]({messages: [me]}), app[method]({messages: [sm]}));
  }
  app.smsIndexSignature=app.makeSMSIndexSignature({messages:[me]});
  app.smsMetaSignature=app.makeSMSMetaSignature({messages:[me]});
  let refreshed=0;
  app.fetchStableSMSList=()=>{refreshed++};
  for(let i=0;i<5;i++) app.handlePolledSMSMeta({messages:[{...me,sender:'other',date:'new'}]});
  assert(refreshed>0, 'replacement in same slot must be reloaded');
  app.messages = [me, sm];
  app.messageIndices = [[1], [1]];
  app.selectedMessages = [0, 1];
  app.requestSMS = async () => {};
  await app.deleteSelectedSMS();
  assert.deepEqual(calls, [
    {action: 'delete_indices', storage: 'ME', indices: '1', fingerprints: 'first'},
    {action: 'delete_indices', storage: 'SM', indices: '1', fingerprints: 'second'}
  ]);
  console.log('PASS storage-aware message identity, change detection and selected deletion');
})().catch(error => { console.error(error); process.exitCode = 1; });
