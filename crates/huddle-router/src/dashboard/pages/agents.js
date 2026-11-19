const IDLE_AFTER=30*MIN;
const agentKind=a=>a.type==='main'?'Main':a.type==='background'?'Background':'Subagent';
const agentLast=a=>a.type==='main'||a.type==='background'?lastT(a.s):Math.max(a.start||0,...aReq(a).map(r=>r.t))||null;
/* a running row with no event for 30 minutes reads Idle */
const agentState=a=>{if(a.state!=='running')return a.state;const l=agentLast(a);return l!=null&&NOW-l>IDLE_AFTER?'idle':'running'};
const agentEnd=a=>a.end||(agentState(a)==='idle'?agentLast(a):NOW);
function agentStatePill(a){const k=agentState(a);if(k==='running')return pill('acc','Running');if(k==='waiting')return `<span class="pill warn"><span class="dot warn"></span><span>${WAIT_WORD[a.s.state]||WAIT_WORD.idle}</span></span>`;if(k==='done')return pill('ok','Done');return pill('off',waitWord(k))}
/* ---------- Agents: the shared list over the live agents ---------- */
const ASPEC={facets:[['state','State'],['kind','Kind'],['project','Project'],['model','Model'],['worktree','Worktree']],ranges:[],sort:'state'};
/* the facet value of an agent row: what the bar counts and the chips filter on */
const AGET={state:agentState,kind:a=>agentKind(a).toLowerCase(),project:a=>a.s.project||'',model:a=>a.model||'',worktree:a=>a.wt?'yes':'no'};
/* the Requests and Tokens counts of the picked range come from the agent totals */
const HA={q:null,at:0,tot:null,err:false,ok:0};
function loadAgentTotals(){if(page!=='agents')return;const q=rangeQuery();if(HA.q===q&&HA.tot&&rfFresh(HA.at))return;
 if(HA.q!==q){HA.tot=null;HA.err=false}HA.q=q;HA.at=Date.now();
 hget(HQ+'totals&by=agent&models=0&'+q).then(d=>{if(HA.q!==q)return;HA.tot=hmap(d);HA.ok=Date.now();HA.err=false;paint()},()=>{if(HA.q!==q)return;HA.err=true;paint()})}
/* one history cell: a background task has no key, a failed load says so, a loading one waits */
const agCell=(a,f)=>{if(a.id==='tasks')return unk('a background task keeps no counts');
 if(HA.err)return `<span class="faint" title="History could not be read">—</span>`;
 const t=hOf(HA.tot,a.s.id+':'+a.id);return t?f(t):`<span class="faint" title="Loading">—</span>`};
const AG_REQ={k:'req',get label(){return `Requests (${rangeText()})`},num:1,sm:1,
 v:a=>a.id==='tasks'?0:n0((hOf(HA.tot,a.s.id+':'+a.id)||HZERO).n),
 h:a=>agCell(a,t=>fmt(t.n))};
const AG_TOK={k:'tok',get label(){return `Tokens (${rangeText()})`},num:1,sm:1,
 v:a=>a.id==='tasks'?0:n0((hOf(HA.tot,a.s.id+':'+a.id)||HZERO).tok_in)+n0((hOf(HA.tot,a.s.id+':'+a.id)||HZERO).tok_out),
 h:a=>agCell(a,t=>`${fmt(t.tok_in)} <span class="faint">/</span> ${fmt(t.tok_out)}`)};
/* the agent cell's link opens Requests filtered by this agent; a click on it must not open the
   row's session drawer, so the link is caught before any row handler sees it */
const agLink=a=>{const inner=a.type==='main'?'<b>Main</b>':`<span class="mono">${agentKind(a)==='Background'?'Background':'Subagent · '+esc(a.type)}</span>`;
 return `<a class="aglk" href="#requests?agent=${lenc(a.s.id+':'+a.id)}" title="Requests of this agent">${inner}</a>`};
const AG_COLS=[
 {k:'agent',label:'Agent',v:a=>a.desc,h:a=>`<div class="ct">${agLink(a)}</div><div class="cs sans">${esc(a.desc)}</div>`},
 {k:'session',label:'Session',v:a=>a.s.project,h:a=>`<div>${esc(a.s.project)}</div><div class="cs">${esc(a.s.sid)}</div>`,sm:1},
 {k:'model',label:'Model',v:a=>a.model,h:a=>modelTag(a.model)},
 {k:'state',label:'State',v:a=>({running:0,waiting:1,done:2,idle:3})[agentState(a)],h:agentStatePill},
 {k:'dur',label:'Ran for',num:1,v:a=>a.start==null?0:agentEnd(a)-a.start,h:a=>`<span class="mono">${a.start==null?'—':agentState(a)==='running'?tspan(a.start,'d'):dur(agentEnd(a)-a.start)}</span>`},
 {k:'req',label:'Requests',num:1,v:a=>aReq(a).length,h:a=>aReq(a).length,sm:1},
 {k:'tok',label:'Tokens in / out',num:1,v:a=>tokInOf(aReq(a))+tokOutOf(aReq(a)),h:a=>`${fmt(tokInOf(aReq(a)))} <span class="faint">/</span> ${fmt(tokOutOf(aReq(a)))}`,sm:1},
 {k:'wt',label:'Worktree',v:a=>a.wt||'',h:a=>wtName(a.wt),sm:1}
];
/* the page swaps the live Requests and Tokens columns for the history-backed ones and marks the
   cells whose values filter (kind, project, model); the session drawer keeps AG_COLS' plain
   live counts, since a facet its page does not carry would wipe that page's list */
const AG_PAGE_COLS=AG_COLS.map(c=>{
 if(c.k==='req')return AG_REQ;if(c.k==='tok')return AG_TOK;
 const fv=c.k==='agent'?a=>['kind',AGET.kind(a)]:c.k==='session'?a=>a.s.project?['project',a.s.project]:null:c.k==='model'?a=>a.model?['model',a.model]:null:null;
 return fv?Object.assign({},c,{fv}):c});
const agSort=st=>{if(!st.sort||st.sort===ASPEC.sort)return null;
 const d=st.sort.charAt(0)==='-'?-1:1,k=d<0?st.sort.slice(1):st.sort;
 return AG_PAGE_COLS.some(c=>c.k===k&&c.v)?{k:k,d:d}:null};
/* the bar's facet counts: one pass per facet over the rows the other facets keep */
function agCounts(){const e=LV.agents;if(!e)return null;const out={};
 ASPEC.facets.forEach(f=>{const k=f[0],rest={f:{}};
  for(const kk in e.st.f)if(kk!==k)rest.f[kk]=e.st.f[kk];
  const c={};lapply(rest,AGENTS,AGET).forEach(a=>{const v=AGET[k](a);if(v!=='')c[v]=(c[v]||0)+1});
  out[k]=Object.keys(c).map(v=>({v:v,n:c[v]})).sort((a,b)=>b.n-a.n||a.v.localeCompare(b.v))});
 return out}
const agTable=rows=>table('agents',AG_PAGE_COLS,rows,{key:a=>a.s.id+':'+a.id,row:a=>'session:'+a.s.id,sort:{k:'state',d:1},stack:1,noun:'agents',why:`No agents in ${rangeText()}.`,state:HA.err?'error':AGENTS.length?'ready':'loading',at:HA.ok});
function agPanel(){const e=LV.agents,st=e?e.st:{f:{},r:{},q:'',sort:'',range:'',from:0,to:0,cols:[]};
 const rows=lapply(st,AGENTS,AGET);
 if(e){e.counts=agCounts();ldraw(e.id)}
 return `<div class="rres"><span class="mono">${rows.length} of ${AGENTS.length} agents</span></div>`+agTable(rows)}
PAGES.agents={title:'Agents',after:loadAgentTotals,body:()=>{const st=lstart('agents',ASPEC,paint);
 SORT.agents=agSort(st)||{k:'state',d:1};
 return head('Agents',`Every main agent, subagent and open background task of the live sessions, with the requests and tokens of ${rangeText()} from history. A row with no activity for 30 minutes reads Idle. Types and descriptions come from the session logs.`)+
  lbar('agents',st,null)+`<div class="card t">${reg('agents',agPanel)}</div>`}};
/* a click on the agent link navigates; nothing else on the page may act on it */
document.addEventListener('click',ev=>{const t=ev.target;if(t&&t.closest&&t.closest('a.aglk'))ev.stopPropagation()},true);
/* a header click sorts and refreshes through the core handler; this writes the sort into the
   hash, so a pasted link reopens the same view */
document.addEventListener('click',ev=>{const t=ev.target,b=t&&t.closest?t.closest('[data-sort]'):null;
 if(!b)return;const pair=String(b.dataset.sort),at=pair.indexOf(':');
 if(at<0||pair.slice(0,at)!=='agents')return;
 const e=LV.agents;if(!e)return;const s=SORT.agents;
 e.st.sort=!s||(s.k==='state'&&s.d>0)?'':(s.d<0?'-':'')+s.k;
 lwrite(e)});
