// Run the actual MV3 worker against a loopback relay without a user browser.
const fs = require('node:fs');
const config = JSON.parse(fs.readFileSync(0, 'utf8'));
const tabs = new Map(), groups = new Map(), attached = new Set();
let tabSeq = 0;
function event() {
  const listeners = new Set();
  return {
    addListener: f => listeners.add(f), removeListener: f => listeners.delete(f),
    fire: (...args) => listeners.forEach(f => f(...args)),
  };
}
global.chrome = {
  alarms: {onAlarm: event()},
  runtime: {
    onInstalled: event(), onStartup: event(), onMessage: event(),
    getURL: name => name, getManifest: () => require('../extension/manifest.json'),
  },
  storage: {local: {get: async () => config}},
  tabs: {
    onCreated: event(), onUpdated: event(), onRemoved: event(),
    query: async ({groupId}) => [...tabs.values()].filter(t => groupId == null || t.groupId === groupId),
    get: async id => tabs.get(id),
    create: async ({url}) => {
      const tab = {id: ++tabSeq, title:'', url, windowId:1, groupId:-1};
      tabs.set(tab.id, tab);
      chrome.tabs.onCreated.fire(tab);
      return tab;
    },
    update: async (id, props) => Object.assign(tabs.get(id),props),
    remove: async id => {
      tabs.delete(id);
      chrome.tabs.onRemoved.fire(id);
    },
    group: async ({groupId, tabIds}) => {
      const id = groupId ?? groups.size+1;
      if (!groups.has(id)) groups.set(id,{id,windowId:1});
      tabIds.forEach(t => tabs.get(t).groupId=id);
      return id;
    },
  },
  tabGroups: {
    onRemoved: event(), onUpdated: event(),
    get: async id => groups.get(id),
    query: async ({title}) => [...groups.values()].filter(g => g.title===title),
    update: async (id,props) => Object.assign(groups.get(id),props),
  },
  debugger: {
    onEvent: event(), onDetach: event(),
    attach: async ({tabId}) => {
      if (attached.has(tabId)) throw new Error('duplicate debugger');
      attached.add(tabId);
    },
    detach: async ({tabId}) => attached.delete(tabId),
    getTargets: async () => [...attached].map(tabId => ({tabId,attached:true})),
    sendCommand: async ({tabId},method,params) => {
      if (!attached.has(tabId)) throw new Error('missing debugger');
      if (method==='Page.getFrameTree') return {frameTree:{frame:{id:'main'}}};
      if (method==='Page.createIsolatedWorld') return {executionContextId:tabId};
      if (method==='Runtime.evaluate') {
        if (params.expression.includes('handoverProbe')) {
          setImmediate(()=>chrome.debugger.onEvent.fire({tabId},'Runtime.bindingCalled',{
            name:'__tukaRequestHandover',executionContextId:tabId,payload:'takeover',
          }));
        }
        return {result:{type:'string',value:groups.get(tabs.get(tabId).groupId)?.title || 'ungrouped'}};
      }
      return {};
    }
  }
};
global.fetch = async () => ({ok:true, json: async () => config, text: async () => 'true'});
require('../extension/background.js');
