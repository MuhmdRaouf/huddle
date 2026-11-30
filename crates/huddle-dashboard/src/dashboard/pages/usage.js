/* history totals for the picked range, read for every range (the 15 min one included) */
const HU={q:null,at:0,day:null,model:null,mmap:null,proj:null,err:false};
function loadUsage(){const q=rangeQuery();if(HU.q===q&&HU.day&&rfFresh(HU.at))return;
 if(HU.q!==q){HU.day=HU.model=HU.mmap=HU.proj=null;HU.err=false}HU.q=q;HU.at=Date.now();
 Promise.all([hget(HQ+'totals&by=day&'+q),hget(HQ+'totals&by=model&'+q),hget(HQ+'totals&by=project&'+q)]).then(([d,m,p])=>{if(HU.q!==q)return;HU.day=arr(d.totals);HU.model=arr(m.totals);HU.mmap=hmap(m);HU.proj=arr(p.totals);HU.err=false;paint()},()=>{if(HU.q!==q)return;HU.err=true;paint()})}
const usageStat=()=>HU.err?`<div class="legendrow badc">Could not load history. Showing the last data.</div>`:HU.day?'':`<div class="legendrow">${checking()}</div>`;

/* the By-model table: the models of the picked range, priced from the totals the page's loader reads */
function modelRows(){const t=Math.max(1,sum(MODELS.map(m=>m.n)));return MODELS.map(m=>Object.assign({share:m.n/t,hit:m.tin?m.cr/m.tin:0,trend:BK.map(x=>(x.byM[m.id]||EMPTY).n)},m))}
function modelPriced(){const t=HU.mmap||{};return rangeRows().map(x=>{const h=t[x.id];return Object.assign({},x,{lane:x.lane||laneOfModel(x.id),cost:h?num(h.cost_usd):null,priced:h?h.priced!==false:true,known:!!h})})}
const perMillion=x=>x.n&&x.tin+x.out?x.cost/(x.tin+x.out)*1e6:null;
const modelPrice=x=>!x.known?(HU.err||HU.mmap?NA:checking()):costCell({cost_usd:x.cost,priced:x.priced,unpriced_n:x.priced?0:x.n});
const modelPer1M=x=>!x.known?(HU.err||HU.mmap?NA:checking()):!x.priced?noPrice:perMillion(x)==null?NA:`<span class="mono" title="Cache reads and writes included">${usd(perMillion(x))}</span>`;
/* the model cell opens Requests filtered by the model; the provider cell filters this table */
const modelLink=id=>id?`<a class="lnk" href="#requests?model=${lenc(id)}" title="Requests of this model">${modelTag(id)}</a>`:NA;
const modelCols=()=>[
 {k:'model',label:'Model',v:x=>x.id,h:x=>modelLink(x.id)},
 {k:'lane',label:'Provider',v:x=>laneName(x.lane),h:x=>`<span class="muted">${esc(laneName(x.lane))}</span>`,fv:x=>x.lane?['lane',x.lane]:null},
 {k:'n',label:'Requests',num:1,v:x=>x.n,h:x=>`<b>${x.n.toLocaleString('en-US')}</b>`},
 {k:'err',label:'Error rate',num:1,v:x=>x.n?x.err/x.n:0,h:x=>x.err?`<span class="badc">${(x.err/x.n*100).toFixed(1)}%</span><div class="cs">${x.err.toLocaleString('en-US')} failed</div>`:'<span class="faint">0</span>'},
 {k:'ttft',label:'Time to first token',num:1,v:x=>x.p50||0,h:x=>x.p50==null?NA:`<span class="mono">${msf(x.p50)}</span>${x.p95!=null?`<div class="cs">p95 ${msf(x.p95)}</div>`:''}`},
 ...(liveRange()?[{k:'speed',label:'Speed',num:1,v:x=>x.speed||0,h:x=>`<span class="mono">${x.speed?Math.round(x.speed)+' tok/s':'—'}</span>`}]:[]),
 {k:'tok',label:'Tokens',num:1,v:x=>x.tin+x.out,h:x=>x.toksKnown===false?tokCell(x.tin,false):`<span class="mono">${fmt(x.tin)} <span class="faint">/</span> ${fmt(x.out)}</span><div class="cs sans">${fmt(x.fresh)} fresh · ${fmt(x.cr)} cached</div>`},
 {k:'hit',label:'Cache hit',num:1,v:x=>x.hit,h:x=>x.toksKnown===false?tokCell(x.hit,false):`<span class="mono">${Math.round(x.hit*100)}%</span>`},
 {k:'cost',label:'API price',num:1,v:x=>x.cost||0,h:modelPrice},
 {k:'per1m',label:'Cost per 1M total tokens',num:1,v:x=>perMillion(x)||0,h:modelPer1M},
 ...(liveRange()?[{k:'sess',label:'Sessions',num:1,v:x=>x.sess||0,h:x=>x.sess==null?'—':x.sess},
  {k:'last',label:'Last used',num:1,v:x=>-(x.last||0),h:x=>`<span class="muted">${tspan(x.last,'a')}</span>`}]:[])];

/* the By-model bar: one facet, the provider; the counts come from the table's rows */
const USPEC={facets:[['lane','Provider']],ranges:[],sort:'-n'};
const UGET={lane:x=>x.lane||''};
const uSort=st=>{if(!st.sort||st.sort===USPEC.sort)return null;
 const d=st.sort.charAt(0)==='-'?-1:1,k=d<0?st.sort.slice(1):st.sort;
 return modelCols().some(c=>c.k===k&&c.v)?{k:k,d:d}:null};
/* the bar's facet counts: one pass over the rows the other facets keep */
function uCounts(){const e=LV.usage;if(!e)return null;const rows=modelPriced(),out={};
 USPEC.facets.forEach(f=>{const k=f[0],rest={f:{}};
  for(const kk in e.st.f)if(kk!==k)rest.f[kk]=e.st.f[kk];
  const c=Object.create(null);lapply(rest,rows,UGET).forEach(x=>{const v=UGET[k](x);if(v!=='')c[v]=(c[v]||0)+1});
  out[k]=Object.keys(c).map(v=>({v:v,n:c[v]})).sort((a,b)=>b.n-a.n||a.v.localeCompare(b.v))});
 return out}
function byModel(){const e=LV.usage,st=e?e.st:{f:{},r:{},q:'',sort:'',range:'',from:0,to:0,cols:[],view:''};
 const rows=lapply(st,modelPriced(),UGET);
 if(e){e.counts=uCounts();ldraw(e.id)}
 const un=sum(rows.filter(x=>x.known&&!x.priced).map(x=>x.n));
 return table('models',modelCols(),rows,{stack:1,sort:{k:'n',d:-1},empty:rangeEmpty()})+(un?`<div class="legendrow"><span>${fmt(un)} requests not priced</span></div>`:'')}

/* Plans and quota: one row per provider the plugin lists, and Claude */
function planRows(){return [{id:'anthropic',name:'Claude',set:true},...PL.rows.map(r=>({id:r.name,name:laneName(r.name),set:r.key===true&&!!r.lane}))].map(x=>Object.assign(x,{q:provQuota(x.id),console:provConsole(x.id)}))}
const planCell=x=>x.q?quotaBody({console:x.console},x.q)+quotaAge(x.q):x.set?(x.id==='anthropic'?'<span class="faint">not reported yet</span>':checking()):'<span class="faint">Not set up</span>';
const planMeter=x=>{const w=x.q&&arr(x.q.windows).filter(w=>num(w.used_pct)!=null);return w&&w.length?meter(Math.max(...w.map(v=>v.used_pct)),Math.max(...w.map(v=>v.used_pct))>=90?'max':'acc'):''};

/* Cost per day, stacked by provider */
function dayCost(){const days=Object.create(null),tot=Object.create(null);
 (HU.day||[]).forEach(d=>{const row=days[d.key]||(days[d.key]=Object.create(null));arr(d.models).forEach(m=>{const l=laneOfModel(m.model),c=n0(m.cost_usd);row[l]=(row[l]||0)+c;tot[l]=(tot[l]||0)+c})});
 const lanes=Object.keys(tot).sort((a,b)=>tot[b]-tot[a]);return {days:Object.keys(days).sort().map(k=>({key:k,by:days[k],sum:sum(Object.values(days[k]))})),lanes,tot}}
const dayLabel=k=>{const p=k.split('-');return `${MON[+p[1]-1]} ${+p[2]}`};
const laneColor=(lanes,l)=>`var(--c${lanes.indexOf(l)%6+1})`;
function costChart(){
 if(!HU.day)return `<div class="card pad">${HU.err?'<span class="badc">Could not load history.</span>':checking()}</div>`;
 const c=dayCost(),max=Math.max(1e-9,...c.days.map(d=>d.sum));
 if(!c.days.length||!sum(c.days.map(d=>d.sum)))return `<div class="card"><div class="allclear">${ic('info')} No priced requests in ${rangeText()}</div></div>`;
 const bars=c.days.map(d=>{const parts=c.lanes.filter(l=>d.by[l]).map(l=>`${laneName(l)} ${usd(d.by[l])}`).join(', ');
  return `<div class="daycol" role="img" aria-label="${esc(dayLabel(d.key))}: ${esc(usd(d.sum))}${parts?`. ${esc(parts)}`:''}" title="${esc(dayLabel(d.key))}: ${esc(usd(d.sum))}"><div class="daystack" data-css="height:${(d.sum/max*100).toFixed(1)}%">${c.lanes.filter(l=>d.by[l]).map(l=>`<i data-css="flex:${d.by[l]};background:${laneColor(c.lanes,l)}"></i>`).join('')}</div></div>`}).join('');
 const lg=c.lanes.map(l=>`<span><span class="sw" data-css="background:${laneColor(c.lanes,l)}"></span> ${esc(laneName(l))} <b>${usd(c.tot[l])}</b></span>`).join('');
 return `<div class="card pad"><div class="daychart">${bars}</div><div class="dayax"><span>${dayLabel(c.days[0].key)}</span><span>${dayLabel(c.days[c.days.length-1].key)}</span><span class="faint">tallest day ${usd(max)}</span></div><div class="legendrow bare">${lg}</div></div>`}
const costTotal=()=>HU.day?(u=>usd(sum(HU.day.map(d=>n0(d.cost_usd))))+(u>0?` · ${fmt(u)} requests not priced`:''))(sum(HU.day.map(d=>n0(d.unpriced_n)))):'—';
const cacheSaved=()=>HU.model?usd(sum(HU.model.map(m=>n0(m.cache_saved_usd)))):'—';

/* Projects x models: total tokens, grouped by repository, for the picked range */
const MATRIX_MODELS=8,MATRIX_ROWS=20;
function matrix(){
 if(!HU.proj)return `<div class="allclear">${HU.err?'<span class="badc">Could not load history.</span>':checking()}</div>`;
 const cells=Object.create(null),mt=Object.create(null);
 HU.proj.forEach(p=>{cells[p.key]=Object.create(null);arr(p.models).forEach(m=>{const v=n0(m.tok_in)+n0(m.tok_out);cells[p.key][m.model]=v;mt[m.model]=(mt[m.model]||0)+v})});
 const ps=HU.proj.filter(p=>sum(Object.values(cells[p.key]))>0).sort((a,b)=>sum(Object.values(cells[b.key]))-sum(Object.values(cells[a.key])));
 if(!ps.length)return `<div class="allclear">${ic('info')} No requests matched to a project in ${rangeText()}</div>`;
 const ms=Object.keys(mt).sort((a,b)=>mt[b]-mt[a]),shown=ms.slice(0,MATRIX_MODELS),hid=ms.slice(MATRIX_MODELS),rows=ps.slice(0,MATRIX_ROWS);
 const cell=(p,m)=>m==='\0'?sum(hid.map(h=>cells[p.key][h]||0)):cells[p.key][m]||0;
 const cols=hid.length?[...shown,'\0']:shown;
 let max=1;rows.forEach(p=>cols.forEach(m=>{max=Math.max(max,cell(p,m))}));
 return `<div class="tbl"><table class="matrix fold"><thead><tr><th>Project</th>${cols.map(m=>m==='\0'?`<th class="num">${hid.length} more models</th>`:`<th class="num">${sw(m)} <span class="mono">${esc(m)}</span></th>`).join('')}<th class="num">Total</th></tr></thead><tbody>${rows.map(p=>`<tr><td data-label="Project"><b class="fw5">${p.key?esc(p.key):'<span class="faint">No project</span>'}</b></td>${cols.map(m=>{const v=cell(p,m);return `<td class="cellv" data-label="${m==='\0'?'More models':esc(m)}" data-css="background:${v?`color-mix(in srgb,var(--accent) ${Math.round(6+v/max*44)}%,transparent)`:'transparent'}">${v?fmt(v):'<span class="faint">·</span>'}</td>`}).join('')}<td class="cellv" data-label="Total"><b>${fmt(sum(Object.values(cells[p.key])))}</b></td></tr>`).join('')}</tbody></table></div>${ps.length>rows.length?`<div class="legendrow">Showing the ${rows.length} projects with the most tokens of ${ps.length}.</div>`:''}`}

/* a By-model link lands with the section in view; a plain one opens at the top */
const usageAfter=()=>{loadUsage();
 if((LV.usage&&LV.usage.st.view)==='model')setTimeout(()=>{const el=document.getElementById('sec-bymodel');if(el)el.scrollIntoView({behavior:REDUCED()?'auto':'smooth',block:'start'})},0)};
PAGES.usage={title:'Usage',after:usageAfter,body:()=>{const ust=lstart('usage',USPEC,paint);
 SORT.models=uSort(ust)||{k:'n',d:-1};
 return head('Usage',`Where the tokens and the money went in ${rangeText()}.`)+reg('rstat',rangeStatus)+reg('ustat',usageStat)+
 `<section>${secH('Plans and quota','<span class="note">checked every 5 minutes while this page is open</span>')}<div class="card t">${reg('plans',()=>table('plans',[
  {k:'name',label:'Provider',h:x=>`<div class="ct">${esc(x.name)}</div>`},
  {k:'plan',label:'Plan or balance',h:x=>`${planCell(x)}${planMeter(x)}`}
 ],planRows(),{stack:1,empty:checking()}))}</div></section>`+
 `<section>${reg('costday',()=>secH('Cost per day',`<span class="note">API price, ${costTotal()} in ${rangeText()}. Plans charge a flat rate.</span>`)+costChart())}</section>`+
 `<section>${secH('Cache')}<div class="card kpis k5">${reg('cachek',()=>{const rm=RM(),cr=sum(rm.map(m=>m.cr)),cw=sum(rm.map(m=>m.cw)),fresh=sum(rm.map(m=>m.fresh)),out=sum(rm.map(m=>m.out));return kpiGrid([
  {k:'Read from cache',v:fmt(cr),d:cr+cw+fresh?`${Math.round(cr/(cr+cw+fresh)*100)}% of input tokens`:'—'},{k:'Written to cache',v:fmt(cw),d:'new prefixes cached'},{k:'Fresh input',v:fmt(fresh),d:'not cached'},{k:'Output',v:fmt(out),d:`${rate(out/(rangeMin()*60))} per second`},
  {k:'Saved by the cache',v:cacheSaved(),d:'vs the full input price'}])})}</div></section>`+
 `<section id="sec-bymodel">${secH('By model',`<span class="note">every model seen in ${rangeText()}</span>`)}<div class="card t">${lbar('usage',ust,null)}${reg('models',byModel)}<div class="legendrow"><span>API price: ${FLAT}. A model with no list price reads no price.</span></div></div>${reg('prices',priceNote)}</section>`+
 `<section>${secH('Projects × models',`<span class="note">total tokens in ${rangeText()}, grouped by repository, darker is more</span>`)}<div class="card t">${reg('matrix',matrix)}</div></section>`}};
/* a header click sorts and refreshes through the core handler; this writes the sort into the
   hash, so a pasted link reopens the same view */
document.addEventListener('click',ev=>{const t=ev.target,b=t&&t.closest?t.closest('[data-sort]'):null;
 if(!b)return;const pair=String(b.dataset.sort),at=pair.indexOf(':');
 if(at<0||pair.slice(0,at)!=='models')return;
 const e=LV.usage;if(!e)return;const s=SORT.models;
 e.st.sort=!s||(s.k==='n'&&s.d<0)?'':(s.d<0?'-':'')+s.k;
 lwrite(e)});
