
const CAUSE={quota:'quota used up'};
/* totals by provider and by failure reason for the picked range */
const HP={q:null,at:0,lane:null,reason:[],err:false};
function loadProviders(){const q=rangeQuery();if(HP.q===q&&HP.lane&&rfFresh(HP.at))return;
 if(HP.q!==q){HP.lane=null;HP.reason=[];HP.err=false}HP.q=q;HP.at=Date.now();
 Promise.all([hget(HQ+'totals&by=lane&'+q),liveRange()?null:hget(HQ+'totals&by=reason&'+q)]).then(([t,r])=>{if(HP.q!==q)return;HP.lane=hmap(t);HP.reason=arr(r&&r.totals);HP.err=false;paint()},()=>{if(HP.q!==q)return;HP.err=true;paint()})}

const snapLane=id=>arr(SNAP.lanes).find(x=>x.id===id)||null;
const lastIsQuota=id=>{const l=snapLane(id);return !!l&&l.quota_out===true};
/* the finished requests of a lane that failed, grouped by the router's reason */
/* the failures of a provider in a longer range, from the history's reason totals */
function histCauses(id){const g=Object.create(null);HP.reason.filter(r=>r.lane===id).forEach(r=>{const k=r.reason||String(r.status);g[k]=(g[k]||0)+n0(r.n)});return Object.entries(g).sort((a,b)=>b[1]-a[1])}
function causes(id){if(!liveRange())return histCauses(id);const l=snapLane(id);return arr(l&&l.causes).map(c=>[String(c.cause),n0(c.count)])}
/* every range counts the window's model rows; the snapshot's lane stats count since start */
function laneNumbers(id){
 const t=HP.lane&&HP.lane[id],cost=t?{cost:num(t.cost_usd),priced:t.priced,unpricedN:n0(t.unpriced_n)}:{cost:null};
 if(liveRange()){const ms=MODELS.filter(m=>m.lane===id);
  return {n:sum(ms.map(m=>n0(m.n))),err:sum(ms.map(m=>n0(m.err))),p50:null,p95:null,tin:sum(ms.map(m=>n0(m.tin))),tout:sum(ms.map(m=>n0(m.out))),...cost}}
 if(!t)return {n:0,err:0,p50:null,p95:null,tin:0,tout:0,cost:null};
 return {n:n0(t.n),err:n0(t.err),tin:n0(t.tok_in),tout:n0(t.tok_out),p50:num(t.ttft_p50),p95:num(t.ttft_p95),...cost}}
function provRows(){
 const mk=(id,r)=>{const La=LANES.find(l=>l.id===id)||null,built=id==='anthropic',q=provQuota(id),qs=quotaState(q);
  const x={id,name:(La&&La.name)||PNAME[id]||id,built,key:built||(!!r&&r.key===true),
   pattern:La?La.match:r&&r.lane||null,laneOn:built||!!(r&&r.lane)||(!!La&&La.state==='live'),
   models:La?La.models:[],nModels:r?n0(r.models):0,nAgents:r?n0(r.agents):0,
   q,console:provConsole(id),reset:qs.reset,quotaOut:qs.out||lastIsQuota(id),causes:causes(id),next:r&&r.next||null,...laneNumbers(id)};
  x.status=provStatus(x);if(!x.next&&x.status[1]==='Needs a fix'&&!built)x.next=`/huddle:${id}:setup`;
  return x};
 const all=[...PL.rows.map(r=>mk(r.name,r)),mk('anthropic',null)];
 all.forEach(x=>{x.rest=x.status[0]==='off'&&!x.n});
 const rest=all.filter(x=>x.rest),live=all.filter(x=>!x.rest);
 rest.forEach((x,i)=>{x.first=i===0});
 const ordered=[...live.filter(x=>x.id==='anthropic'),...live.filter(x=>x.id!=='anthropic'),...rest];
 return ordered}
const provSetUp=()=>provRows().filter(x=>!x.built&&['Working','Out of quota','Failing'].includes(x.status[1])).length;
const provTotal=()=>PL.rows.length;
const errPct=x=>x.n?`${(x.err/x.n*100).toFixed(1)}%`:'';
const causeText=([k,n])=>`${n} ${CAUSE[k]||k}`;
const errCell=x=>!x.n?NA:x.err?`<span class="badc"><b>${x.err.toLocaleString('en-US')}</b> · ${errPct(x)}</span>${x.causes.length?`<div class="cs cw">${esc(x.causes.map(causeText).join(' · '))}</div>`:''}`:'<span class="faint">0</span>';
const statusCell=x=>`${pill(x.status[0],x.status[1])}${x.status[1]==='Out of quota'?`<div class="cs cw">${x.reset?`quota used up, resets ${resetAt(x.reset)}`:'quota used up'}</div>`:x.status[1]==='Failing'?`<div class="cs cw">${errPct(x)} of requests failed</div>`:''}`;
function quotaCell(x){const q=x.q;
 if(x.status[0]==='off'||!q)return NA;
 return `<div${num(q.fetched_ms)!=null?` title="Checked at ${clock(q.fetched_ms).slice(0,5)}"`:''}>${quotaBody(x,q)}${quotaAge(q)}</div>`}
const nextHint=x=>x.status[1]==='Out of quota'?'<div class="cs cw sans">Wait for the reset or add credit</div>':x.status[1]==='Failing'?'<a class="lnk" href="#errors">See the errors</a>':'';
const priceCell=x=>x.cost==null?(x.n&&!HP.lane?checking():NA):costCell({cost_usd:x.cost,priced:x.priced,n:x.n,unpriced_n:x.unpricedN});
const servedCell=x=>{const m=x.models.length||x.nModels;return `${m} model${m===1?'':'s'}${x.built?'':` · ${x.nAgents} agent${x.nAgents===1?'':'s'}`}`};
const provStat=()=>liveRange()?'':HP.err?`<div class="legendrow badc">Could not load history. Showing the last data.</div>`:HP.lane?'':`<div class="legendrow">${checking()}</div>`;
const errSplit=r=>{const e=r.filter(x=>x.err).sort((a,b)=>b.err-a.err);return e.length?e.slice(0,3).map(x=>`${esc(x.name)} ${x.err.toLocaleString('en-US')}`).join(' · '):'no errors'};
/* #providers?provider=<p> (the link /huddle:<p>:models opens): the query goes at once, and that provider's drawer opens
   once the provider list is in; each refresh of the page checks again */
let PDEEP=null;
function provDeep(){const id=new URLSearchParams(location.hash.split('?')[1]||'').get('provider');if(id!=null){PDEEP=id;history.replaceState(null,'','#providers')}
 if(PDEEP==null||PL.state!=='ready')return;const k=PDEEP;PDEEP=null;if(provRows().some(p=>p.id===k))setTimeout(()=>openDrawer('provider:'+k))}
PAGES.providers={title:'Providers',after:()=>{loadProviders();provDeep()},body:()=>head('Providers','Where your model requests go, and what each provider still needs.',reg('provn',()=>PL.rows.length?`<span class="note">${provSetUp()}/${provTotal()} set up</span>`:''))+reg('pstat',()=>{provDeep();return provStat()})+
 `<div class="card kpis k3">${reg('provk',()=>{const r=provRows(),n=sum(r.map(x=>x.n)),e=sum(r.map(x=>x.err));return kpiGrid([
  {k:'Set up',v:PL.rows.length?provSetUp():'—',small:PL.rows.length?`of ${provTotal()}`:'',d:PL.rows.length?'with a key and a lane':'Checking…'},
  {k:'Requests',v:n.toLocaleString('en-US'),d:`in ${rangeText()}, every provider`},
  {k:'Errors',v:e.toLocaleString('en-US'),d:n?`${(e/n*100).toFixed(1)}% of requests · ${errSplit(r)}`:'no requests in range'}])})}</div>`+
 `<div class="card t">${reg('lanes',()=>table('lanes',[
  {k:'name',label:'Provider',h:x=>`<div class="ct">${esc(x.name)}</div>${x.pattern?`<div class="cs">${esc(x.pattern)}</div>`:''}<div class="cs sans">${servedCell(x)}</div>`},
  {k:'status',label:'Status and next step',cls:'stc',h:x=>`<div class="stw">${statusCell(x)}${x.next?cmd(x.next):nextHint(x)}</div>`},
  {k:'quota',label:'Plan or balance',h:quotaCell},
  {k:'n',label:'Requests',num:1,h:x=>x.n?`<b>${x.n.toLocaleString('en-US')}</b>`:NA},
  {k:'err',label:'Errors',h:errCell},
  {k:'ttft',label:'Time to first token',num:1,h:x=>x.n&&x.p50!=null?`<span class="mono">${msf(x.p50)}</span>${x.p95!=null?`<div class="cs">p95 ${msf(x.p95)}</div>`:''}`:NA},
  {k:'tok',label:'Tokens',num:1,h:x=>x.n?`<span class="mono">${fmt(x.tin)} <span class="faint">/</span> ${fmt(x.tout)}</span>`:NA},
  {k:'cost',label:'API price',num:1,h:priceCell}
 ],provRows(),{stack:1,row:x=>'provider:'+x.id,cls:x=>x.rest?x.first?'dim sep':'dim':'',empty:PL.state==='checking'?checking():'No providers found'}))}<div class="legendrow"><span><b>Working</b> its lane answers</span><span><b>Out of quota</b> the plan or balance is used up</span><span><b>Failing</b> over 20% of requests in range failed</span><span><b>Needs a fix</b> traffic or a lane without a key, or a key without a lane</span><span><b>Not set up</b> optional; run the command to add it</span></div><div class="legendrow"><span>Time to first token reads p50 / p95. Tokens read in / out. API price is the list price, not what a plan charges.</span></div></div>`+
 `<div class="notebox">${ic('info')}<span>Keys stay in the operating system's key store. This page only learns whether a key exists, never its value.</span></div>`};
/* models:start */
/* A provider's model list, read when its drawer opens. TEXT_GEN moves on every drawer open and close,
   so an answer that lands after either is dropped. It works on the loopback and through a configured dashboard host
   alike. A row shows the model's name and a "new" tag for a model huddle does not know yet; the id stays in the POST.
   Names and errors reach the page through esc(). */
let MP=null;
/* how many of the provider's models are in /model, out of the models its list holds once that list is in */
const inModel=x=>{const m=MP&&MP.id===x.id&&MP.g===TEXT_GEN&&MP.st==='ok'?arr(MP.d.models).length:0;return m?`${x.nModels} of ${m} in /model`:`${x.nModels} in /model`};
function loadPick(id){const g=TEXT_GEN,m={id,g,st:'loading'};MP=m;
 fetch('/huddle-router/models?provider='+encodeURIComponent(id),{credentials:'same-origin',cache:'no-store'})
  .then(x=>x.json().then(d=>x.ok?{st:'ok',d}:{st:'error',err:d&&typeof d.error==='string'&&d.error}),()=>({st:'error'}))
  .then(v=>{if(MP!==m||g!==TEXT_GEN)return;Object.assign(m,v);renderDrawer(true)})}
function modelsBlock(id){if(!MP||MP.id!==id||MP.g!==TEXT_GEN)loadPick(id);const m=MP,d=m.d;
 const body=m.st==='loading'?'<div class="allclear">loading…</div>':m.st==='error'?`<div class="mpm badc">${esc(m.err||'The list could not be loaded.')}</div>`:
  (d.source==='built-in'?'<div class="mpm">List unknown: showing the built-in list.</div>':'')+
  `<div class="card list">${arr(d.models).map((x,i)=>`<label class="li mpk"><input type="checkbox" data-mpick="${i}"${x.picked?' checked':''}${m.busy?' disabled':''}><span class="grow">${esc(x.name)}</span>${x.state==='new'?'<span class="tag acc">new</span>':''}</label>`).join('')||`<div class="allclear">${ic('info')} No models listed</div>`}</div>`+
  (d.more_new>0?`<div class="mpm">${n0(d.more_new)} more new model${d.more_new===1?'':'s'} not shown.</div>`:'');
 return `<div><h4>Models</h4>${body}${m.msg?`<div class="mpm${m.bad?' badc':''}">${esc(m.msg)}</div>`:''}</div>`}
/* a tick posts every ticked id in list order; any answer but 200 puts the boxes back */
document.addEventListener('change',e=>{const c=e.target.closest&&e.target.closest('[data-mpick]'),m=MP;if(!c||!m||m.st!=='ok'||m.busy)return;
 const ms=arr(m.d.models),was=ms.map(x=>x.picked),g=m.g;ms[+c.dataset.mpick].picked=c.checked;m.busy=1;m.msg='';renderDrawer(true);
 fetch('/huddle-router/models',{method:'POST',credentials:'same-origin',headers:{'content-type':'application/json'},body:JSON.stringify({provider:m.id,ids:ms.filter(x=>x.picked).map(x=>x.id)})})
  .then(x=>x.json().catch(()=>({})).then(d=>[x.status===200,d]),()=>[false,{}])
  .then(([ok,d])=>{if(MP!==m||g!==TEXT_GEN)return;m.busy=0;m.bad=!ok;
   if(ok)m.msg=d.restart?'Saved. Restart Claude Code to see the change in /model.':'';
   else{ms.forEach((x,i)=>{x.picked=was[i]});m.msg=d.error||arr(d.lines).join(' ')||'Not saved.'}
   renderDrawer(true)})});
/* models:end */
