function speed(r){if(r.dur==null||r.ttft==null||!r.out||r.dur<=r.ttft)return null;return r.out/((r.dur-r.ttft)/1e3)}
const REASON={quota:'quota used up',overloaded_error:'overloaded',rate_limit_error:'rate limited',upstream:'upstream failed'};
/* why a request failed, in plain words; a cancelled request already says so in its status */
function reasonChip(r){if(r.status==null||r.status===200||r.status===499)return '';
 const t=r.status===429&&r.reason==='quota'?'quota used up':r.status===529?'overloaded':r.status===429?'rate limited':REASON[r.reason]||r.reason||'';
 return t?`<div class="cs">${pill(r.status===429?'warn':'bad',t)}</div>`:''}
function whoCell(r){const last=x=>String(x).split(':').pop(),ag=r.a?(r.a.type==='main'?'main':r.a.desc||last(r.a.type)):r.agentId?last(r.agentId):'—';
 const s=r.s?`${esc(r.s.project||r.s.name)} <span class="mono faint">${esc(String(r.s.sid).slice(0,8))}</span>`:unk('session not in the live list');
 return `<div>${s}</div><div class="cs sans">${esc(ag)}${r.up?` · <span class="mono">${esc(r.up)}</span>`:''}</div>`}
/* live rows carry no price; the last 15 minutes of history do, keyed by upstream id */
const RC={map:Object.create(null),at:0,busy:false};
function loadReqCost(){if(RC.busy||rfFresh(RC.at))return;RC.busy=true;RC.at=Date.now();
 hget(HQ+'search&range=15m&limit=500').then(d=>{const m=Object.create(null);arr(d.rows).forEach(x=>{if(x.upstream_id&&num(x.cost_usd)!=null)m[x.upstream_id]=x.cost_usd});RC.map=m;RC.busy=false;paint()},()=>{RC.busy=false})}
const reqCost=r=>r.cost!=null?r.cost:r.up&&RC.map[r.up]!=null?RC.map[r.up]:null;
/* one token cell for the requests page: the count, else why it is missing, else what a live
   200 still waits for, else a dash; a history row carries its reason in tokens_note */
const reqTok=(v,r)=>v!=null?fmt(v):r&&r.tn?`<span class="faint"${r.tn.text?` title="${esc(r.tn.text)}"`:''}>not recorded</span>`:r&&!r.h&&r.status===200?'<span class="faint">waiting for the session log</span>':unk('the router kept no count');
const REQ_COLS=[
 {k:'time',label:'Time',p:1,v:r=>r.t,h:r=>`<span class="mono muted">${r.h?when(r.t):clock(r.t)}</span>`},
 {k:'status',label:'Status',p:2,v:r=>r.status==null?0:r.status,h:r=>reqStatus(r)+reasonChip(r),fv:r=>r.status==null?null:['status',r.status===200?'ok':r.status===499?'left':'error']},
 {k:'lane',label:'Provider',v:r=>r.lane,h:r=>`<span class="muted">${esc(provName(r.lane))}</span>`,fv:r=>r.lane?['lane',r.lane]:null},
 {k:'model',label:'Model',p:3,v:r=>r.m,h:r=>modelTag(r.m),fv:r=>r.m?['model',r.m]:null},
 {k:'who',label:'Session · agent · upstream id',v:r=>r.s?r.s.project:'',h:whoCell,fv:r=>r.s?['session',r.s.id]:null},
 {k:'router',label:'Router',num:1,v:r=>r.rt||0,h:r=>`<span class="mono">${r.rt==null?'—':r.rt<1?'<1 ms':r.rt+' ms'}</span>`},
 {k:'ttft',label:'1st token',t:'Time to first token',num:1,v:r=>r.ttft||0,h:r=>`<span class="mono">${msf(r.ttft)}</span>`},
 {k:'in',label:'In',num:1,v:r=>n0(r.in),h:r=>reqTok(r.in,r)},
 {k:'cr',label:'Cache read',num:1,v:r=>n0(r.cr),h:r=>reqTok(r.cr,r)},
 {k:'cw',label:'Cache write',num:1,v:r=>n0(r.cw),h:r=>reqTok(r.cw,r)},
 {k:'out',label:'Out',num:1,v:r=>n0(r.out),h:r=>reqTok(r.out,r)},
 {k:'cost',label:'API price',num:1,v:r=>n0(reqCost(r)),h:r=>{const c=reqCost(r);return c==null?unk('not priced'):costCell({cost_usd:c})}}
];
/* the kept history row shape, shared with Errors */
const hrow=(x,i)=>{const cr=num(x.cache_read),cw=num(x.cache_write),ti=num(x.tokens_in);
 return {h:1,id:'h'+(x.upstream_id||x.at_ms+'-'+i),t:num(x.at_ms),capture:num(x.capture),status:num(x.status),reason:x.reason||null,m:x.model||'',lane:x.lane||'',ttft:num(x.ttft_ms),dur:num(x.dur_ms),rt:x.router_us==null?null:x.router_us/1000,st:x.stream,cn:x.conn===0?'fresh':x.conn===1?'reused':null,dl:x.dial_ms,qb:x.req_bytes,ab:x.resp_bytes,at:x.attempts,tn:x.tokens_note||null,
  in:ti==null||cr==null||cw==null?null:Math.max(0,ti-cr-cw),cr,cw,out:num(x.tokens_out),stop:x.stop||null,up:x.upstream_id||null,agentId:x.agent||null,cost:num(x.cost_usd),
  s:x.session?{id:x.session,sid:x.session,name:x.session,project:x.project||''}:null,a:x.agent?{type:x.agent,desc:''}:null}};
/* ---------- Requests: one server-filtered table over live and history ---------- */
const RSPEC={facets:[['status','Status'],['model','Model'],['lane','Provider'],['project','Project'],['session','Session'],['agent','Agent'],['reason','Reason']],
 ranges:[['dur','Duration'],['ttft','1st token'],['tok_in','In'],['tok_out','Out']],sort:'-at',q:1,
 views:[['','List'],['cause','By cause']]};
/* the list state; drawers.js reads its request rows from HS.rows; at is the last good load */
const HS={data:null,rows:[],err:false,seq:0,cursor:null,stack:[],off:0,newest:0,new:0,fetched:'',at:0},REQ_PAGE=100;
/* column sort keys the server owns; every other column sorts only the visible page */
const RSORT={time:'at',ttft:'ttft',in:'tok_in',out:'tok_out'};
const SRV_SORTS=['at','dur','ttft','tok_in','tok_out'];
const FACETS='facets=status,model,lane,project,agent,reason';
const reqSt=()=>(LV.requests||{}).st||{f:{},r:{},q:'',sort:'',range:'',from:0,to:0,cols:[]};
const reqKeyset=st=>st.sort===''||st.sort==='-at';
const reqClean=st=>!lcount(st)&&!st.q&&reqKeyset(st);
function reqQuery(st){return HQ+'search&'+rangeQuery()+'&'+lserver(st)+'&'+FACETS+'&limit='+REQ_PAGE+(HS.cursor?'&before='+HS.cursor:HS.off?'&offset='+HS.off:'')}
function reqReset(){HS.cursor=null;HS.stack=[];HS.off=0;HS.new=0}
function reqLoad(){const e=LV.requests;if(!e)return;const q=reqQuery(e.st),n=++HS.seq;HS.fetched=q;
 hget(q).then(d=>{if(n!==HS.seq)return;HS.data=d&&typeof d==='object'?d:null;HS.rows=arr(HS.data&&HS.data.rows).map(hrow);HS.err=false;HS.at=Date.now();
  const ms=HS.rows.map(r=>r.t).filter(t=>t!=null);if(ms.length)HS.newest=Math.max(HS.newest,Math.max(...ms));
  paint()},()=>{if(n!==HS.seq)return;HS.err=true;paint()})}
/* a history tick counts the rows newer than the newest shown one and, on a clean page 1 at the
   top with no drawer, loads them at once; otherwise the pill waits for its click */
function reqAuto(){const st=reqSt();
 return window.scrollY<=200&&!DR&&!HS.cursor&&!HS.stack.length&&!HS.off&&!lcount(st)&&!st.q&&reqKeyset(st)}
function reqTick(){const e=LV.requests;if(!e||reqSt().view==='cause'||!HS.newest||HS.newest>=curRange().to)return;
 const q=HQ+'search&'+tzQuery()+'&'+lserver(e.st)+'&from='+(HS.newest+1)+'&to='+Date.now()+'&limit=1';
 hget(q).then(d=>{if(!d||typeof d!=='object')return;HS.new=n0(d.total);
  if(HS.new>0&&reqAuto()){reqReset();reqLoad()}else paint()},()=>{})}
function reqPage(dir){const st=reqSt(),d=HS.data;if(!d)return;
 if(reqKeyset(st)){
  if(dir==='next'){if(!d.next)return;HS.stack.push(HS.cursor);HS.cursor=String(d.next)}
  else{if(!HS.stack.length)return;HS.cursor=HS.stack.pop()}}
 else{
  if(dir==='next'){if(HS.off+HS.rows.length>=n0(d.total))return;HS.off+=HS.rows.length}
  else{if(!HS.off)return;HS.off=Math.max(0,HS.off-HS.rows.length)}}
 reqLoad()}
function reqChange(){reqReset();if(reqSt().view==='cause'){loadErrors();return}reqLoad()}
/* a header with a server key sorts on the server; the others keep the visible-page sort */
function lonsort(id,k){const e=LV.requests;if(!e||id!=='req')return false;const key=RSORT[k];if(!key)return false;
 e.st.sort=(SORT.req&&SORT.req.d<0?'-':'')+key;reqReset();lwrite(e);ldraw(e.id);reqLoad();return true}
/* starts the list from the hash: a saved link carrying a mode key and filter keys opens with its
   filters (mode drops, the no-filter status class any lands on no chip); a sort the server does
   not own drops */
function reqStart(){const st=lstart('requests',RSPEC,reqChange);
 const s=st.f.status;if(s){s.in=s.in.filter(v=>v!=='any');if(!s.in.length&&!s.out.length)delete st.f.status}
 if(st.sort&&SRV_SORTS.indexOf(st.sort.replace(/^-/,''))<0)st.sort='';
 reqReset();if(st.view!=='cause'){const q=reqQuery(st);if(q!==HS.fetched)reqLoad()}
 return st}
/* the view seg: the key lives in the list state, the hash carries it, and the page re-renders */
function reqView(k){const e=LV.requests;if(!e)return;e.st.view=k;lwrite(e);render()}
const reqRows=st=>reqClean(st)?REQS.filter(r=>r.status==null).reverse().concat(HS.rows):HS.rows.slice();
const reqClientSort=()=>{const s=SORT.req;return s&&!RSORT[s.k]?s:null};
const reqSortText=st=>{const L={at:'Time',dur:'Duration',ttft:'1st token',tok_in:'In',tok_out:'Out'};
 const s=reqKeyset(st)?'-at':st.sort,desc=s.charAt(0)==='-',k=L[desc?s.slice(1):s]||'Time';
 return k+(desc?' desc':' asc')};
const reqPrevOn=st=>reqKeyset(st)?HS.stack.length>0:HS.off>0;
const reqNextOn=st=>{const d=HS.data;if(!d)return false;return reqKeyset(st)?!!d.next:HS.off+HS.rows.length<n0(d.total)};
/* newest first pages by cursor: each page before this one held REQ_PAGE rows */
function reqResults(st){const d=HS.data,n=HS.rows.length,tot=d?n0(d.total):0,at=reqKeyset(st)?HS.stack.length*REQ_PAGE:HS.off;
 return `<div class="rres"><span class="mono">${n?at+1+'–'+(at+n):'0'} of ${tot.toLocaleString('en-US')}</span><span class="faint">· sorted by ${reqSortText(st)} · ${esc(rangeText())}</span>`+
  `<button type="button" class="rpre" data-rp="prev"${reqPrevOn(st)?'':' disabled'}>Prev</button><button type="button" data-rp="next"${reqNextOn(st)?'':' disabled'}>Next</button></div>`}
function reqPanel(){const st=reqSt(),d=HS.data;
 const pill=HS.new>0?`<button type="button" class="rnew" data-rnew role="status">${HS.new.toLocaleString('en-US')} new</button>`:'';
 return (pill?`<div class="rnewrow">${pill}</div>`:'')+reqResults(st)+
  table('req',REQ_COLS,reqRows(st),{key:r=>r.id,row:r=>'request:'+r.id,sort:reqClientSort()||{k:'time',d:-1},nosort:!reqClientSort(),stack:1,
   noun:'requests',state:HS.err?'error':d?'ready':'loading',at:HS.at,
   why:`No requests in ${rangeText()}. Start a Claude Code session through the router.`})+clampNote(d)+pricesLine(d)}
PAGES.requests={title:'Requests',after:()=>{if(reqSt().view==='cause'){loadProviders();loadErrors()}},
 body:()=>{const st=reqStart();
 return head('Requests',`Every request in ${rangeText()}, newest first. Prompt text is shown only in a request's drawer, and only when capture is on.`,seg('view',RSPEC.views,st.view||''))+
  lbar('requests',st,null)+
  (st.view==='cause'?errCauseBody():`<div class="card t">${reg('req',reqPanel)}</div>`)}};
