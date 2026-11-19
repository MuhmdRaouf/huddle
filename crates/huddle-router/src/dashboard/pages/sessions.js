const SESS_STATES=[['needs_you','Needs you'],['working','Working'],['background','Background'],['your_turn','Your turn'],['done','Done'],['idle','Idle']];
const skey=s=>SESS_STATES.some(x=>x[0]===s.state)?s.state:'idle';
function sessPill(s){const k=skey(s);
 if(k==='needs_you')return `<span class="pill warn"><span class="dot warn pulse"></span><span>${WAIT_WORD[k]} ${tspan(s.waitingSince,'d',1)}</span></span>`;
 if(k==='working')return pill('acc',WAIT_WORD[k]);
 if(k==='background')return pill('acc',WAIT_WORD[k]+(s.openTasks?' '+s.openTasks:''));
 if(k==='your_turn')return `<span class="pill warn">${ic('alert')}<span>${WAIT_WORD[k]} ${tspan(s.waitingSince,'d',1)}</span></span>`;
 if(k==='done')return pill('ok','Done');
 return `<span class="pill off">${ic('minus')}<span>${waitWord(k)} ${tspan(lastT(s),'d',1)}</span></span>`}
function sessCache(s){const l=cacheLeft(s);return `<div>${cacheCell(s)}</div>${l!=null&&l<=0&&s.ctxTok?`<div class="cs">Next message re-reads ${fmt(s.ctxTok)} tokens</div>`:''}`}
/* the shared range columns, hidden on a phone */
const HC=histCols(s=>hOf(HT.ses,s.id)),hideOnPhone=(c,cls)=>Object.create(c,{sm:{value:1},cls:{value:cls||''}});
const SESS_TBL_COLS=[
 {k:'state',label:'State',v:s=>SESS_STATES.findIndex(x=>x[0]===skey(s))*1e13-(lastT(s)||0),h:sessPill,fv:s=>['state',skey(s)]},
 {k:'title',label:'Session',v:s=>s.name,h:s=>`<div class="ct">${esc(s.name)}</div><div class="cs">${esc([s.project,s.branch,s.sid].filter(Boolean).join(' · '))}</div>`,cls:'fit',fv:s=>s.project?['project',s.project]:null},
 {k:'model',label:'Model',v:s=>mainA(s).model,h:s=>modelTag(mainA(s).model),fv:s=>mainA(s).model?['model',mainA(s).model]:null},
 {k:'ctx',label:'Context',num:1,v:s=>s.ctx==null?-1:s.ctx,h:ctxCell},
 {k:'cache',label:'Prompt cache',v:s=>{const l=cacheLeft(s);return l==null?-1e12:l},h:sessCache,sm:1,cls:'fit'},
 hideOnPhone(HC[0]),
 {k:'errors',label:'Errors',num:1,v:s=>n0((hOf(HT.ses,s.id)||HZERO).err),h:s=>hCell(hOf(HT.ses,s.id),t=>t.err?`<span class="badc">${fmt(t.err)}</span>`:'<span class="faint">0</span>'),sm:1},
 hideOnPhone(HC[2],'tight'),
 {k:'last',label:'Last activity',num:1,v:s=>-(lastT(s)||0),h:s=>`<span class="muted">${tspan(lastT(s),'a')}</span>`,sm:1}
];
/* ---------- Sessions: the shared list over the session logs ---------- */
const SSPEC={facets:[['state','State'],['project','Project'],['model','Model'],['activity','Activity']],ranges:[],sort:'state'};
const sessActivity=s=>ACTIVE_STATES.includes(skey(s))?'active now':(lastT(s)||0)>=startOfDay(NOW)?'today':'older';
/* the facet value of a session: what the bar counts and the chips filter on */
const SGET={state:skey,project:s=>s.project||'',model:s=>mainA(s).model||'',activity:sessActivity};
const sessSort=st=>{if(!st.sort||st.sort===SSPEC.sort)return null;
 const d=st.sort.charAt(0)==='-'?-1:1,k=d<0?st.sort.slice(1):st.sort;
 return SESS_TBL_COLS.some(c=>c.k===k&&c.v)?{k:k,d:d}:null};
/* the bar's facet counts: one pass per facet over the rows the other facets keep */
function sessCounts(){const e=LV.sessions;if(!e)return null;const rows=sessShown(),out={};
 SSPEC.facets.forEach(f=>{const k=f[0],rest={f:{}};
  for(const kk in e.st.f)if(kk!==k)rest.f[kk]=e.st.f[kk];
  const c={};lapply(rest,rows,SGET).forEach(s=>{const v=SGET[k](s);if(v!=='')c[v]=(c[v]||0)+1});
  out[k]=Object.keys(c).map(v=>({v:v,n:c[v]})).sort((a,b)=>b.n-a.n||a.v.localeCompare(b.v))});
 return out}
const sessTable=rows=>table('sess',SESS_TBL_COLS,rows,{key:s=>s.id,row:s=>'session:'+s.id,sort:{k:'state',d:1},stack:1,noun:'sessions',why:`No sessions in ${rangeText()}.`,state:HT.err?'error':SESS.length?'ready':'loading',at:HT.at});
/* the shown count, then everything the router holds, then the range */
function sessPanel(){const e=LV.sessions,st=e?e.st:{f:{},r:{},q:'',sort:'',range:'',from:0,to:0,cols:[]};
 const rows=lapply(st,sessShown(),SGET);
 if(e){e.counts=sessCounts();ldraw(e.id)}
 return `<div class="rres"><span class="mono">${rows.length} of ${SESS.length} sessions</span><span class="faint">· ${esc(rangeText())}</span></div>`+sessTable(rows)}
/* the list follows the global range: a session stays listed while it is live (needs you, working,
 background) or has a request inside the range; before the totals load, or when they fail, every
 session is listed */
const sessShown=()=>!HT.ses||HT.err?SESS:SESS.filter(s=>ACTIVE_STATES.includes(skey(s))||hOf(HT.ses,s.id).n>0);
PAGES.sessions={title:'Sessions',body:()=>{const st=lstart('sessions',SSPEC,paint);
 SORT.sess=sessSort(st)||{k:'state',d:1};
 return head('Sessions',`Claude Code sessions, with the requests, tokens and API price of ${rangeText()}. Paths, branches, titles and subagents come from Claude Code\'s own session logs, read only while this page is open.`)+
  lbar('sessions',st,null)+`<div class="card t">${reg('sess',sessPanel)}</div>`}};
/* a header click sorts and refreshes through the core handler; this writes the sort into the
   hash, so a pasted link reopens the same view */
document.addEventListener('click',ev=>{const t=ev.target,b=t&&t.closest?t.closest('[data-sort]'):null;
 if(!b)return;const pair=String(b.dataset.sort),at=pair.indexOf(':');
 if(at<0||pair.slice(0,at)!=='sess')return;
 const e=LV.sessions;if(!e)return;const s=SORT.sess;
 e.st.sort=!s||(s.k==='state'&&s.d>0)?'':(s.d<0?'-':'')+s.k;
 lwrite(e)});
