// Windows 桌面短回归。只连接本次启动的 WebView2，所有下载和凭据位于独立目录。
import {spawn,execFileSync} from 'node:child_process';
import {once} from 'node:events';
import {createServer} from 'node:http';
import net from 'node:net';
import path from 'node:path';
import {mkdir,mkdtemp,readFile,writeFile} from 'node:fs/promises';
import assert from 'node:assert/strict';
import {setTimeout as delay} from 'node:timers/promises';
import {connectPage,waitFor} from './lib/webview-check.mjs';

const evidence=path.resolve(process.argv[2]??'artifacts/rust-v2/v2-11');
const scratch=path.resolve('.scratch/rust-v2');
await mkdir(scratch,{recursive:true});
const directory=await mkdtemp(path.join(scratch,'desktop-'));
const archive=process.argv[3];
const portable=path.join(directory,'portable');
// ZIP 模式先校验归档；工作目录与 EXE 分开，以实际启动证明默认数据根跟随程序。
const releaseCheck=(...args)=>JSON.parse(execFileSync('python',['-X','utf8','scripts/lib/release-check.py',...args],{encoding:'utf8',windowsHide:true}));
const build=archive?releaseCheck('unpack',path.resolve(archive),portable):null;
const profile=path.join(archive?portable:directory,'data-v2');
await mkdir(evidence,{recursive:true});
const data=Buffer.alloc(256*1024,83);
let release=false,fail=true;
// 流式小文件保留暂停和退出窗口，单字节探测始终可立即完成。
const source=createServer((req,res)=>{
  const range=/^bytes=(\d+)-(\d+)$/.exec(req.headers.range??'');
  const start=range?Number(range[1]):0, end=range?Number(range[2])+1:data.length;
  if(req.url.includes('missing') || (req.url.includes('failed') && fail && end-start>1)){res.writeHead(404).end();return;}
  const headers={'Content-Length':end-start,'ETag':'"controlled"'};
  if(range) headers['Content-Range']=`bytes ${start}-${end-1}/${data.length}`;
  res.writeHead(range?206:200,headers);
  if(end-start===1 || !req.url.includes('slow')){res.end(data.subarray(start,end));return;}
  let offset=start;
  const tick=setInterval(()=>{const next=Math.min(end,offset+(release?16384:64));res.write(data.subarray(offset,next));offset=next;if(offset===end){clearInterval(tick);res.end();}},20);
  res.once('close',()=>clearInterval(tick));
});
source.listen(0,'127.0.0.1');await once(source,'listening');
const base='http://127.0.0.1:'+source.address().port+'/';
const listen=net.createServer();listen.listen(0,'127.0.0.1');await once(listen,'listening');const port=listen.address().port;await new Promise(r=>listen.close(r));
const env={...process.env,WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS:'--remote-debugging-port='+port+' --remote-debugging-address=127.0.0.1'};
if(archive) delete env.OPENTDM_V2_DATA_DIR;
else env.OPENTDM_V2_DATA_DIR=profile;
const executable=archive?path.join(portable,'OpenTDM-V2.exe'):path.resolve('target/debug/OpenTDM-V2.exe');
const app=spawn(executable,[],{cwd:directory,windowsHide:true,stdio:['ignore','ignore','inherit'],env});
const exited=once(app,'exit');const sessions=[];
/** 只选择本次进程的模态窗口，使用标准按钮消息，避免向用户桌面发送全局键盘输入。 */
function modal(command,title='',pid=app.pid,expectedText=''){
  execFileSync('python',['-X','utf8','-c',`import ctypes as c,time,sys
from ctypes import wintypes as w
u=c.windll.user32
pid,action,title=int(sys.argv[1]),int(sys.argv[2]),sys.argv[3]
found=[]
@c.WINFUNCTYPE(w.BOOL,w.HWND,w.LPARAM)
def visit(h,p):
 proc=w.DWORD();u.GetWindowThreadProcessId(h,c.byref(proc))
 cls=c.create_unicode_buffer(100);u.GetClassNameW(h,cls,100)
 name=c.create_unicode_buffer(180);u.GetWindowTextW(h,name,180)
 if proc.value==pid and cls.value=='#32770' and u.IsWindowVisible(h) and (not title or name.value==title): found.append(h)
 return True
for _ in range(80):
 u.EnumWindows(visit,0)
 if found:break
 time.sleep(.05)
assert found,'未找到当前进程的指定模态窗口'
if sys.argv[4]:
 texts=[]
 @c.WINFUNCTYPE(w.BOOL,w.HWND,w.LPARAM)
 def child(h,p):
  value=c.create_unicode_buffer(500);u.GetWindowTextW(h,value,500);texts.append(value.value);return True
 u.EnumChildWindows(found[0],child,0)
 assert any(sys.argv[4] in value for value in texts),texts
u.SendMessageW(found[0],0x111 if action else 0x10,action,0)
for _ in range(80):
 if not u.IsWindowVisible(found[0]):break
 time.sleep(.025)`,String(pid),String(command),title,expectedText],{windowsHide:true});
}
/** 读取真实宿主页面，保存截图并断言最小视口没有文档级横向溢出。 */
async function page(fragment){
 const target=await waitFor(async()=>{try{return (await(await fetch('http://127.0.0.1:'+port+'/json/list')).json()).find(p=>p.url.includes(fragment));}catch{return false;}},fragment);
 const session=await connectPage(target);sessions.push(session);return session;
}
async function capture(session,name){const {data}=await session.command('Page.captureScreenshot',{format:'png'});await writeFile(path.join(evidence,name+'.png'),Buffer.from(data,'base64'));}
async function viewport(session,width,height,scale){
 await session.command('Emulation.setDeviceMetricsOverride',{width,height,deviceScaleFactor:scale,mobile:false});
 assert.ok(await session.evaluate('document.documentElement.scrollWidth<=innerWidth+1'));
}
try{
 const main=await page('tauri.localhost');const js=main.evaluate;
 await waitFor(()=>js("document.querySelector('#status')?.textContent==='就绪'"),'服务启动');
 await js("(async()=>{globalThis.bridge=(await import('./bridge/desktop.js')).desktop})()");
 const call=(name,arg)=>js('bridge.'+name+'('+ (arg===undefined?'':JSON.stringify(arg))+')');
 const click=async id=>{await waitFor(()=>js('!!document.getElementById('+JSON.stringify(id)+') && !document.getElementById('+JSON.stringify(id)+').disabled'),id);return js('document.getElementById('+JSON.stringify(id)+').click()');};
 const fill=(id,value)=>js('(()=>{const e=document.getElementById('+JSON.stringify(id)+');e.value='+JSON.stringify(value)+';e.dispatchEvent(new Event("input",{bubbles:true}));})()');
 const snapshot=()=>call('readTaskList');
 const task=async(name,predicate)=>waitFor(async()=>{const t=(await snapshot()).view.tasks.find(t=>t.filename===name);return t&&predicate(t)&&t;},name);
 if(build){
   const rows=[];
   assert.equal((await call('readBootstrapStatus')).version,build.version);
   // 单一快照记录当时的真实工作分块，配置档位本身不作为实际活动数。
   const sample=(label,detail,task)=>rows.push({label,detail,at:new Date().toISOString(),
     connections:task?.connections??0,active:task?.activeTransfers??0,written:task?.downloaded??0,
     processes:releaseCheck('resources',String(app.pid))});
   sample('空闲',false);
   for(const connections of [1,8,16,32]){
     const filename='resource-'+connections+'.bin';
     const added=await call('addDownload',{submission:'resource-case-'+connections,url:base+'slow-'+filename,filename,directory,connections});
     assert.equal(added.error,'');
     const running=()=>task(filename,t=>t.activeTransfers===connections&&t.downloaded>0);
     sample('传输',false,await running());
     if(connections===8){
       // 在同一任务开关详情，关闭前另外取暂停快照，保留详情渲染进程的实际占用。
       await call('openTaskDetails',{id:added.id});
       const detail=await page('details.html');
       await waitFor(()=>detail.evaluate("document.querySelector('#task-name')?.textContent==='resource-8.bin'"),'活动详情');
       sample('传输',true,await running());
       assert.equal((await call('pauseTask',{id:added.id})).error,'');
       await task(filename,t=>t.state==='paused');
       sample('暂停空闲',true);
       await detail.evaluate("(async()=>{await (await import('./bridge/desktop.js')).desktop.closeDetails()})()").catch(()=>{});
       await waitFor(async()=>!(await(await fetch('http://127.0.0.1:'+port+'/json/list')).json()).some(p=>p.url.includes('details.html')),'详情已关闭');
       sample('暂停空闲',false);
     }
     const removed=await call('controlTasks',{action:'Remove',ids:[added.id]});
     assert.equal(removed.items[0].error,'');
     await waitFor(async()=>!(await snapshot()).view.tasks.some(t=>t.id===added.id),'清理取样任务');
   }
   await writeFile(path.join(evidence,'resources.json'),JSON.stringify({build,rows},null,2));
 }
 await click('add');await fill('directory',directory);await click('choose-directory');modal(0);
 await waitFor(()=>js("!document.querySelector('#choose-directory').disabled"),'取消目录选择');assert.equal(await js("document.querySelector('#directory').value"),directory);
 await fill('url',base+'slow.bin');await fill('filename-input','slow.bin');await fill('connections-input','2');await capture(main,'add');await click('submit-add');
 const slow=await task('slow.bin',t=>t.downloaded>0);await waitFor(()=>js("!!document.querySelector('#tasks tr')"),'列表推送');
 // 记录同一真实传输的可见和隐藏推送间距，界面读取不计入事件数量。
 await js("(async()=>{globalThis.times=[];globalThis.unsubscribe=await __TAURI__.window.getCurrentWindow().listen('downloads:snapshot',()=>times.push(performance.now()));})()");
 for(const [hidden,minimum] of [[false,500],[true,2000]]){
   await call('setListVisibility',{hidden});await js('times.length=0');
   await waitFor(()=>js('times.length>=3'),'列表推送间隔');
   const times=await js('times.slice(-3)');assert.ok(times[2]-times[1]>=minimum-45,JSON.stringify(times));
 }
 await call('setListVisibility',{hidden:false});
 await js("document.querySelector('#tasks tr').click()");await click('pause');await task('slow.bin',t=>t.state==='paused');
 await waitFor(()=>js("!document.querySelector('#configure-connections').disabled"),'并发可编辑');await click('configure-connections');await fill('task-connections-input','4');await capture(main,'connections');await click('connections-save');await task('slow.bin',t=>t.connections===4);
 await delay(2300);const idle=await js('times.length');await delay(650);assert.equal(await js('times.length'),idle);await js('unsubscribe()');
 await click('hf-credentials');await capture(main,'credentials');await fill('hf-token','hf_isolated_fixture');await click('hf-save');await waitFor(async()=>(await call('readHfCredentialStatus')).configured,'受保护凭据保存');await click('hf-clear');await waitFor(async()=>!(await call('readHfCredentialStatus')).configured,'清除凭据');await click('hf-close');
 await click('add');await click('add-batch-mode');await fill('batch-urls',base+'failed.bin'+'\n'+base+'missing');await fill('directory',directory);await click('submit-add');
 await waitFor(()=>js("document.querySelector('#batch-summary').textContent.includes('已接收 1，未接收 1')"),'批量逐项回执');
 await capture(main,'batch');await click('cancel-add');
 const failure=await task('failed.bin',t=>t.state==='failed');await call('openTaskDetails',{id:failure.id});const detail=await page('details.html');
 await waitFor(()=>detail.evaluate("document.querySelector('#task-name')?.textContent==='failed.bin'"),'失败详情');
 assert.ok(await detail.evaluate("document.querySelector('#error-attempts').textContent.includes('12') && document.querySelector('#error-reason').textContent.includes('404')"));
 await capture(detail,'failure');await detail.evaluate("document.querySelector('#copy-diagnostic').click()");
 await waitFor(()=>detail.evaluate("document.body.innerText.includes('诊断已复制')"),'系统剪贴板回执');
 for(const id of [slow.id,failure.id,slow.id]){await call('selectTaskDetails',{id});}
 await waitFor(()=>detail.evaluate("document.querySelector('#task-name').textContent==='slow.bin'"),'详情选择版本');
 for(const scale of [1,1.25,1.5]){await viewport(main,760,520,scale);await capture(main,'main-'+scale);await viewport(detail,520,420,scale);await capture(detail,'detail-'+scale);}
 fail=false;const retry=await call('retryTask',{id:failure.id});assert.equal(retry.error,'');await task('failed.bin',t=>t.state==='completed');assert.deepEqual(await readFile(path.join(directory,'failed.bin')),data);
 assert.equal((await call('revealCompletedFile',{id:failure.id})).error,'');
 // 焦点和勾选互相独立，隐藏的暂停任务不进入当前分类的删除确认。
 await js("document.querySelector('#select-visible').click();document.querySelector('[data-filter=已完成]').click()");
 await waitFor(()=>js("document.querySelector('#selection-summary').textContent.includes('隐藏 1')"),'隐藏选择');

 await call('selectTaskDetails',{id:failure.id});await waitFor(()=>detail.evaluate("document.querySelector('#task-name').textContent==='failed.bin'"),'完成详情');
 await js("document.querySelector('tr[data-id='+ "+JSON.stringify(failure.id)+" +']').click()");await click('remove');assert.ok(await js("document.querySelector('#remove-summary').textContent.includes('1')"));await capture(main,'remove');await click('remove-confirm');
 await waitFor(async()=>!(await snapshot()).view.tasks.some(t=>t.id===failure.id),'删除记录');
 await waitFor(()=>detail.evaluate("document.querySelector('#task-name').textContent==='—'"),'删除详情空态');assert.deepEqual(await readFile(path.join(directory,'failed.bin')),data);
 await detail.evaluate("(async()=>{await (await import('./bridge/desktop.js')).desktop.closeDetails()})()").catch(()=>{});
 await js("document.querySelector('[data-filter=全部任务]').click()");await call('resumeTask',{id:slow.id});const active=await task('slow.bin',t=>t.state==='downloading');
 await call('requestAppClose');modal(7,'保存并退出');await task('slow.bin',t=>t.downloaded>active.downloaded);
 // 仅在本次临时库注入暂停提交错误，核验窗口保留及同一实例可重试保存。
 const sql=statement=>execFileSync('python',['-c','import sqlite3,sys; db=sqlite3.connect(sys.argv[1]); db.executescript(sys.argv[2]); db.close()',path.join(profile,'metadata.sqlite3'),statement],{windowsHide:true});
 sql("CREATE TRIGGER test_stop BEFORE UPDATE OF state ON tasks WHEN NEW.state='paused' BEGIN SELECT RAISE(ABORT,'test'); END;");
 await call('requestAppClose');modal(6,'保存并退出');await waitFor(()=>js("!document.querySelector('#retry-close').hidden"),'保存失败反馈');await capture(main,'saving');
 sql('DROP TRIGGER test_stop;');await click('retry-close');await Promise.race([exited,delay(7000).then(()=>{throw Error('保存退出超时');})]);
 assert.equal(app.exitCode,0);
 if(build){
   // 从解压目录的数据库复核退出回执；避免用页面缓存的进度代替已落盘状态。
   const states=execFileSync('python',['-c','import sqlite3,sys; db=sqlite3.connect(sys.argv[1]); print(db.execute("select state from tasks").fetchall())',path.join(profile,'metadata.sqlite3')],{encoding:'utf8'});
   assert.ok(states.trim()==="[('paused',)]",states);
   // 将未知 SQLite 与非法目录分别交给同一解压 EXE；核对原生提示、退出码及库的原字节。
   const unknown=path.join(directory,'unknown','data-v2');
   await mkdir(unknown,{recursive:true});
   const database=path.join(unknown,'metadata.sqlite3');
   execFileSync('python',['-c','import sqlite3,sys; db=sqlite3.connect(sys.argv[1]); db.execute("create table example(value text)"); db.close()',database]);
   const original=await readFile(database);
   for(const [root,reason] of [[unknown,'无法识别此任务数据库'],[path.join(directory,'wrong-root'),'以 data-v2 结尾']]){
     const blocked=spawn(executable,[],{cwd:directory,windowsHide:true,env:{...env,OPENTDM_V2_DATA_DIR:root}});
     const ended=once(blocked,'exit');
     try{
       modal(0,'OpenTDM V2',blocked.pid,reason);
       const [code]=await Promise.race([ended,delay(5000).then(()=>{throw Error('启动拒绝退出超时');})]);
       assert.equal(code,1);
     }finally{if(blocked.exitCode===null){blocked.kill();await ended;}}
   }
   assert.deepEqual(await readFile(database),original);
 }
 console.log('真实桌面短回归通过');
}finally{for(const session of sessions)session.close();if(app.exitCode===null){app.kill();await exited;}source.closeAllConnections();source.close();}
