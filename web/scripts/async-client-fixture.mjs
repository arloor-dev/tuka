// Local-only UI harness: real production component and fetch path, no account
// or app DB. Expose only the synthetic session's read APIs, never a general proxy.
import http from 'node:http';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
const port = Number(process.env.TUKA_ASYNC_FIXTURE_PORT);
if (!Number.isInteger(port) || port <= 0 || port > 65535) throw Error('expected fixture port');
const root = fileURLToPath(new URL('../', import.meta.url));
const { outputFiles } = await build({absWorkingDir:root, bundle:true, write:false, jsx:'automatic',
  define:{'process.env.NODE_ENV':'"production"'}, stdin:{resolveDir:root,loader:'tsx',contents:`
import {createRoot} from 'react-dom/client';
import {AsyncTasks} from './app/components/agent/AsyncTasks';
const target={id:'fixture',name:'fixture',baseUrl:location.origin,token:'q'.repeat(32),connectionMode:'direct',createdAt:0};
createRoot(document.getElementById('root')).render(<AsyncTasks target={target} sessionId="chat" onStatus={()=>{}} onOpenGallery={()=>{}}/>);
// This page is also executable with an isolated headless browser's --dump-dom.
const verify=new URLSearchParams(location.search).get('verify');
if(verify){
 const wait=async(find)=>{const until=Date.now()+6000; while(Date.now()<until){const v=find();if(v)return v;await new Promise(r=>setTimeout(r,30))}throw Error('element missing');};
 const button=(s)=>wait(()=>Array.from(document.querySelectorAll('button')).find(b=>b.textContent.includes(s)));
 (async()=>{if(verify==='terminal')(await button('后台任务')).click();
 const row=await button('shell ·');const label=row.textContent;if(verify==='terminal'&&!label.includes('已取消'))throw Error('not cancelled');row.click();
 await wait(()=>document.querySelector('pre')?.textContent.includes('READY-native'));
 (await button('stderr')).click(); await wait(()=>document.querySelector('pre')?.textContent.includes('fixture-stderr'));
 document.body.dataset.verified=verify; document.body.dataset.row=label;
 })().catch(e=>{document.body.dataset.failure=e.message});
}`}});
const server=http.createServer(async (req,res)=>{
  if(req.method!=='GET'){res.writeHead(405).end();return;}
  if(req.url==='/' || /^\/\?verify=(active|terminal)$/.test(req.url)){res.setHeader('Content-Type','text/html; charset=utf-8');res.end('<title>Async client fixture</title><main id="root"></main><script src="/ui.js"></script>');return;}
  if(req.url==='/ui.js'){res.setHeader('Content-Type','text/javascript');res.end(outputFiles[0].contents);return;}
  if(!/^\/api\/chat\/sessions\/chat\/async-tasks(?:\/[\da-f-]{36}\/output(?:\?[^#]*)?)?$/.test(req.url)){res.writeHead(404).end();return;}
  try {
    const upstream=await fetch(`http://127.0.0.1:${port}${req.url}`,{headers:{Authorization:req.headers.authorization||''},redirect:'error',signal:AbortSignal.timeout(5000)});
    res.writeHead(upstream.status,{'Content-Type':'application/json','Cache-Control':'no-store'}).end(await upstream.text());
  } catch {res.writeHead(502).end();}
});
server.listen(0,'127.0.0.1',()=>console.log(`http://127.0.0.1:${server.address().port}/`));
