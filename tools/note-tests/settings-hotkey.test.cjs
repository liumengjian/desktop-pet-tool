const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const elements = new Map(), events = {}, calls = [];
let failRecord = false;
function el(id) {
  if (!elements.has(id)) elements.set(id, {
    value:'', textContent:'', placeholder:'', checked:false, disabled:false, style:{}, dataset:{}, classList:{remove(){},toggle(){}},
    focus(){}, setAttribute(k,v){this[k]=v;}, removeAttribute(k){delete this[k];},
    addEventListener(type,fn){events[id+':'+type]=fn;}
  });
  return elements.get(id);
}
const invoke = async (name,args) => {
  calls.push([name,args]);
  if(name==='config_get') return {lang:'zh',tempDir:'temp',noteHotkey:['Ctrl','K']};
  if(name==='note_set_hotkey_recording' && args.active && failRecord) throw new Error('recording unavailable');
};
const context=vm.createContext({console,setTimeout,clearTimeout,window:{
  __TAURI__:{core:{invoke}}, I18N:{t:key=>key,setLang(){}},
  addEventListener(type,fn){events['window:'+type]=fn;},alert(message){calls.push(['alert',message]);}
},document:{getElementById:el,createElement:()=>el('dynamic'),addEventListener(type,fn){events['document:'+type]=fn;},body:{appendChild(){}}},alert(message){calls.push(['alert',message]);}});
const code=fs.readFileSync('ui/settings.html','utf8').match(/<script>([\s\S]*?)<\/script>/)[1];
vm.runInContext(code,context);
const settle=()=>new Promise(r=>setTimeout(r,0));
async function click(id){await events[id+':click']({preventDefault(){}});await settle();}
async function key(code,key,more={}){
  await events['document:keydown']({code,key,repeat:false,ctrlKey:false,shiftKey:false,altKey:false,metaKey:false,preventDefault(){},stopPropagation(){},...more});
  await settle();
}
(async()=>{
 await settle();
 assert.equal(el('hotkeyInput').value,'Ctrl+K');
 await click('hotkeyBtn');
 assert(calls.some(([name,args])=>name==='note_set_hotkey_recording'&&args.active));
 assert.equal(el('saveBtn').disabled,false,'save must be available once recording suppression is ready');
 await key('KeyC','c');await key('KeyV','v');
 assert.equal(el('hotkeyInput').value,'C+V','recorder must keep accepting keys');
 await key('KeyV','v',{repeat:true});
 assert.equal(el('hotkeyInput').value,'C+V','repeat must not duplicate');
 await key('Enter','Enter');
 assert(calls.some(([name,args])=>name==='note_set_hotkey_recording'&&!args.active));
 await click('hotkeyBtn');await key('KeyZ','z');await key('Escape','Escape');
 assert.equal(el('hotkeyInput').value,'C+V','Escape must restore previous chord');
 await click('hotkeyInput');await key('KeyK','中',{ctrlKey:true,shiftKey:true});
 assert.equal(el('hotkeyInput').value,'Ctrl+Shift+K','physical code works with IME');
 await click('saveBtn');
 const saved=calls.filter(([name])=>name==='config_set').at(-1)[1].newCfg;
 assert.equal(JSON.stringify(saved.noteHotkey),JSON.stringify(['Ctrl','Shift','K']));
 await click('hotkeyBtn');await key('F12','F12',{altKey:true});await key('Enter','Enter');
 assert.equal(el('hotkeyInput').value,'Alt+F12');
 await click('hotkeyBtn');await key('KeyC','c');await events['window:blur']();await settle();
 assert.equal(el('hotkeyInput').value,'Alt+F12','blur cancels recording');
 await click('hotkeyBtn');await key('ControlLeft','Control',{ctrlKey:true});await key('Enter','Enter');
 assert.equal(el('hotkeyInput').value,'Alt+F12','modifier-only recording must preserve usable chord');
 await click('hotkeyBtn');await key('Numpad0','0');await key('NumpadAdd','+');await click('hotkeyBtn');
 assert.equal(el('hotkeyInput').value,'Num0+Num+','numpad must use backend-supported key names');
 await click('hotkeyClearBtn');assert.equal(el('hotkeyInput').value,'');
 failRecord=true;await click('hotkeyBtn');
 assert.equal(vm.runInContext('recording',context),false,'failed backend suppression must not record');
 assert.equal(el('saveBtn').disabled,false);
 console.log('Settings hotkey recorder: PASS (C+V, dedupe, IME, save, Escape, blur, F12, clear, errors)');
})().catch(error=>{console.error(error);process.exitCode=1;});
