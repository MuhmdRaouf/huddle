/* ---------- the shared list filter bar and the view in the URL ---------- */
/* ls:start */
/* One list view lives in the page's hash: st={f:{key:{in:[],out:[]}},r:{key:[lo,hi]},q:'',sort:'',
   range:'',from:0,to:0,cols:[],view:''}; a spec is {facets:[[key,label]],ranges:[[key,label]],
   sort:'-at',views:[[key,label]]}.
   key=a,b includes values, -key=a excludes, key=lo..hi filters a number range with either end
   optional, and sort, q, view, range (or from and to) and cols carry the rest of the view. A comma
   inside a value is written %2C; keys the spec does not name are dropped. */
const ldec=v=>{try{return decodeURIComponent(v)}catch(e){return v}};
const lenc=v=>encodeURIComponent(v);
const lnum=v=>{const s=String(v);if(!s.length)return null;const n=Number(s);return isFinite(n)?n:null};
const lrng=v=>{const s=String(v),i=s.indexOf('..');if(i<0)return null;const lo=lnum(s.slice(0,i)),hi=lnum(s.slice(i+2));
 return lo==null&&hi==null?null:[lo,hi]};
const lpairs=q=>String(q||'').split('&').filter(Boolean).map(p=>{const i=p.indexOf('=');
 return [i<0?ldec(p):ldec(p.slice(0,i)),i<0?'':p.slice(i+1)]});
function lparse(qs,spec){
 const st={f:Object.create(null),r:Object.create(null),q:'',sort:'',range:'',from:0,to:0,cols:[],view:''},fac=Object.create(null),rng=Object.create(null);
 (spec.facets||[]).forEach(x=>fac[x[0]]=1);
 (spec.ranges||[]).forEach(x=>rng[x[0]]=1);
 lpairs(qs).forEach(([k,raw])=>{
  let out=false,key=k;
  if(key.charAt(0)==='-'){out=true;key=key.slice(1)}
  if(key==='sort')st.sort=ldec(raw);
  else if(key==='q')st.q=ldec(raw);
  else if(key==='range')st.range=ldec(raw);
  else if(key==='from')st.from=lnum(raw)||0;
  else if(key==='to')st.to=lnum(raw)||0;
  else if(key==='cols')st.cols=raw?raw.split(',').map(ldec).filter(Boolean):[];
  else if(key==='view')st.view=ldec(raw);
  else if(rng[key]&&!out){const r=lrng(raw);if(r)st.r[key]=r}
  else if(fac[key]){const vals=raw.split(',').map(ldec).filter(v=>v!=='');
   if(vals.length){const side=st.f[key]||(st.f[key]={in:[],out:[]}),list=out?side.out:side.in;
    vals.forEach(v=>{if(!list.includes(v))list.push(v)})}}
 });
 return st}
function lformat(st,spec){
 const p=[];
 (spec.facets||[]).forEach(x=>{const s=st.f[x[0]];if(!s)return;
  if(s.in.length)p.push(x[0]+'='+s.in.map(lenc).join(','));
  if(s.out.length)p.push('-'+x[0]+'='+s.out.map(lenc).join(','))});
 (spec.ranges||[]).forEach(x=>{const r=st.r[x[0]];if(!r||(r[0]==null&&r[1]==null))return;
  p.push(x[0]+'='+(r[0]==null?'':r[0])+'..'+(r[1]==null?'':r[1]))});
 if(st.sort&&st.sort!==spec.sort)p.push('sort='+lenc(st.sort));
 if(st.range)p.push('range='+lenc(st.range));
 else if(st.from||st.to)p.push('from='+st.from+'&to='+st.to);
 if(st.q)p.push('q='+lenc(st.q));
 if(st.cols.length)p.push('cols='+st.cols.map(lenc).join(','));
 if(st.view)p.push('view='+lenc(st.view));
 return p.join('&')}
function ladd(st,key,val,mode){const side=st.f[key]||(st.f[key]={in:[],out:[]}),list=mode==='out'?side.out:side.in,other=mode==='out'?side.in:side.out;
 const at=other.indexOf(val);if(at>=0)other.splice(at,1);
 if(!list.includes(val))list.push(val);
 return st}
function lremove(st,key,val){const s=st.f[key];if(!s)return st;
 ['in','out'].forEach(m=>{const at=s[m].indexOf(val);if(at>=0)s[m].splice(at,1)});
 if(!s.in.length&&!s.out.length)delete st.f[key];
 return st}
function lclear(st){st.f=Object.create(null);st.r=Object.create(null);return st}
function lcount(st){let n=0;
 for(const k in st.f)n+=st.f[k].in.length+st.f[k].out.length;
 for(const k in st.r)if(st.r[k][0]!=null||st.r[k][1]!=null)n++;
 return n}
/* the client-side match for a page that filters its own rows: a row matches when every include
   list holds its value and no exclude list does; getters maps a facet key to the row's value */
function lapply(st,rows,get){return rows.filter(r=>{for(const k in st.f){
  const g=get[k],v=g?g(r):null,side=st.f[k];
  if(side.in.length&&!side.in.includes(v))return false;
  if(side.out.includes(v))return false}
 return true})}
/* the query string for /huddle-router/history?view=search: one key=value pair per value so the
   server never splits on a comma, ranges, q and sort as they are; the time range stays with rangeQuery() */
function lserver(st){const p=[];
 for(const k of Object.keys(st.f)){st.f[k].in.forEach(v=>p.push(k+'='+lenc(v)));
  st.f[k].out.forEach(v=>p.push('-'+k+'='+lenc(v)))}
 for(const k of Object.keys(st.r)){const r=st.r[k];if(r[0]==null&&r[1]==null)continue;
  p.push(k+'='+(r[0]==null?'':r[0])+'..'+(r[1]==null?'':r[1]))}
 if(st.q)p.push('q='+lenc(st.q));
 if(st.sort)p.push('sort='+lenc(st.sort));
 return p.join('&')}
/* ls:end */
/* One list per page: LV[page]={id,spec,st,onchange,fpick,counts}; the bar's element is #id. */
const LV={};
let LWIRED=false;
/* the open phone filter sheet: {id,facet}, null when shut. The sheet lives outside the patched
   bar, so a pick redraws the bar without rebuilding the sheet under the finger. */
let LSO=null;
const lq=()=>location.hash.split('?')[1]||'';
const lfind=id=>Object.values(LV).find(x=>x.id===id);
const lflabel=(id,k)=>{const e=lfind(id);if(!e)return k;
 const f=(e.spec.facets||[]).concat(e.spec.ranges||[]).find(x=>x[0]===k);return f?f[1]:k};
const lfacetOpts=id=>{const e=lfind(id);if(!e)return[];
 return (e.spec.facets||[]).map(x=>{const vals=arr(e.counts&&e.counts[x[0]]);
  return {k:x[0],t:x[1]+(vals.length?' ('+vals.length+')':'')}})};
/* One chip per chosen value or range, in the order the bar draws them, plus Clear all. */
function lchipsHtml(id,st){const chips=[];
 Object.keys(st.f).forEach(k=>{st.f[k].in.forEach(v=>chips.push([k,v,0]));st.f[k].out.forEach(v=>chips.push([k,v,1]))});
 Object.keys(st.r).forEach(k=>{const r=st.r[k];if(r[0]==null&&r[1]==null)return;
  chips.push([k,(r[0]==null?'':r[0])+'..'+(r[1]==null?'':r[1]),0])});
 return chips.length?'<div class="lchips">'+chips.map(c=>`<span class="lchip${c[2]?' ex':''}"><span class="lk">${esc(lflabel(id,c[0]))}${c[2]?' not':''}</span> ${esc(c[1])}<button type="button" class="lrx" data-lrm="${esc(c[0]+':'+c[1])}" aria-label="Remove ${esc(c[1])}">&times;</button></span>`).join('')+
  '<button type="button" class="lclr" data-lclear>Clear all</button></div>':''}
/* The bar. On a desk it is the + Filter menu with the chips; the phone row in front of them is a
   Filters button over the bottom sheet, and the sheet carries the same data- attributes. */
function lbarHtml(id,st){const e=lfind(id);
 const n=lcount(st);
 return `<div class="lbar" id="${esc(id)}" role="group" aria-label="Filters">`+
  `<button type="button" class="mbtn lfs" id="mb-${esc(id)}-sheet" data-lsheet="${esc(id)}">Filters${n?` <span class="n">${n}</span>`:''}</button>`+
  (e&&e.spec.q?`<input class="search lsq" data-lq="${esc(id)}" placeholder="Search" value="${esc(st.q)}">`:'')+
  `<div class="pmenu ladd"><button type="button" class="mbtn" id="mb-${esc(id)}-add" data-mbtn="${esc(id)}-add" aria-haspopup="listbox" aria-expanded="false" aria-label="Add a filter">+ Filter${n?` <span class="n">${n}</span>`:''}${CHEVRON}</button></div>`+
  lchipsHtml(id,st)+
  '</div>'}
/* The sheet's panel: the facet list, or one facet's values behind it, with the chips below. */
function lsheetInner(id){const e=lfind(id);
 const facet=LSO&&LSO.id===id?LSO.facet:null,opts=lfacetOpts(id);
 return `<div class="lshd"><b>Filters</b><button type="button" class="btn sm" data-lsx>Done</button></div><div class="lsbody">`+
  (facet?`<button type="button" class="bar" data-lfacet="">‹ ${esc(lflabel(id,facet))}</button><div>${lvalsHtml(id,facet)}</div>`
   :opts.map(f=>`<button type="button" class="bar" data-lfacet="${esc(f.k)}">${esc(f.t)}${CHEVRON}</button>`).join('')||'<div class="lve">No filters</div>')+
  lchipsHtml(id,e.st)+
  '</div>'}
/* The bar and its sheet: the wrap ships hidden, sits outside the patched bar, and the panel
   fills when the sheet opens. */
function lbar(id,st,counts){const e=lfind(id);if(e)e.counts=counts;
 return lbarHtml(id,st)+`<div class="lswrap" id="lsw" hidden><div class="scrim on" data-lsx></div><div class="lsheet" id="lsheet" role="dialog"></div></div>`}
/* One facet's values with their counts, include or exclude each; the popover and the sheet share it. */
function lvalsHtml(id,key){const e=lfind(id),vals=arr(e&&e.counts&&e.counts[key]);
 return vals.length?vals.map(v=>{const on=e.st.f[key]&&e.st.f[key].in.includes(v.v);
  return `<div class="lvrow"><button type="button" class="lv${on?' on':''}" data-lo="${esc(key+':'+v.v)}" title="Show only ${esc(v.v)}"><span class="lvv">${esc(v.v)}</span>${num(v.n)!=null?`<span class="n">${fmt(v.n)}</span>`:''}</button>`+
   `<button type="button" class="lvx" data-lx="${esc(key+':'+v.v)}" title="Exclude ${esc(v.v)}" aria-label="Exclude ${esc(v.v)}">&#8800;</button></div>`}).join('')
  :'<div class="lve">No values loaded yet</div>'}
/* The values popover of one facet: its top values with their counts, include or exclude each. */
function lopenVals(id,key){
 lcloseVals();
 const e=lfind(id),btn=$('#mb-'+id+'-add');if(!e||!btn)return;
 e.fpick=key;
 const list=document.createElement('div');
 list.className='lvals';list.dataset.for=id;list.setAttribute('role','menu');
 list.setAttribute('aria-label',lflabel(id,key)||key);
 setHtml(list,lvalsHtml(id,key));
 btn.parentNode.appendChild(list);btn.setAttribute('aria-expanded','true');
 void list.offsetWidth;list.classList.add('on');
 const box=list.getBoundingClientRect();
 if(box.bottom>innerHeight-8)list.classList.add('up');
 if(box.right>innerWidth-8)list.classList.add('left');
 const first=list.querySelector('button');if(first)first.focus()}
function lcloseVals(){$$('.lvals').forEach(l=>{const b=$('#mb-'+l.dataset.for);if(b)b.setAttribute('aria-expanded','false');
 l.classList.remove('on');setTimeout(()=>l.remove(),REDUCED()?0:120)})}
/* Opens the phone sheet: the wrap shows, the panel draws, the Done button takes the focus. */
function lsheetOpen(id){if(!lfind(id))return;LSO={id,facet:null};
 document.getElementById('lsw').hidden=false;
 ldrawSheet(id,'[data-lsx]')}
function lsheetClose(){if(!LSO)return;const b=$('#mb-'+LSO.id+'-sheet');LSO=null;
 document.getElementById('lsw').hidden=true;
 if(b)b.focus()}
/* Redraws the open sheet's panel and puts the focus on the selector's first control, so a drill
   into a facet lands on its first value; a plain redraw after a pick restores focus by itself. */
function ldrawSheet(id,sel){const el=document.getElementById('lsheet');if(!el||!LSO||LSO.id!==id)return;
 patch(el,lsheetInner(id));
 if(sel){const f=el.querySelector(sel);if(f)f.focus()}}
function ldraw(id){const e=lfind(id),el=document.getElementById(id);if(e&&el)patch(el,lbarHtml(id,e.st))}
function lwrite(e){const q=lformat(e.st,e.spec);history.replaceState(null,'','#'+page+(q?'?'+q:''))}
/* Applies one include or exclude pick from the bar or a drawer, then rewrites the hash. */
function lfilter(pair,mode){const at=pair.indexOf(':');if(at<0)return;const e=LV[page];if(!e)return;
 ladd(e.st,pair.slice(0,at),pair.slice(at+1),mode);lcloseVals();ldraw(e.id);lset(e.id)}
/* Removes one chip: a range chip drops the whole range, a value chip drops one value. */
function lunfilter(pair){const at=pair.indexOf(':');if(at<0)return;const e=LV[page];if(!e)return;
 const key=pair.slice(0,at),val=pair.slice(at+1);
 if((e.spec.ranges||[]).some(x=>x[0]===key))delete e.st.r[key];else lremove(e.st,key,val);
 ldraw(e.id);lset(e.id)}
function lset(id){const e=Object.values(LV).find(x=>x.id===id);if(!e)return;
 lwrite(e);ldraw(id);if(e.onchange)e.onchange(e.st);
 if(LSO&&LSO.id===id)ldrawSheet(id)}
/* Starts the page's list: reads the hash into the state, applies the range it carries, draws the bar. */
function lstart(id,spec,onchange){
 lwire();
 if(LSO&&LSO.id!==id)LSO=null;
 const st=lparse(lq(),spec);
 LV[page]={id,spec,st,onchange,fpick:null,counts:null};
 MENUS[id+'-add']={label:'Add a filter',opts:()=>lfacetOpts(id),cur:()=>null,pick:k=>lopenVals(id,k)};
 if(st.range&&st.range!==HIST.range&&RANGES.some(x=>x[0]===st.range)){setRange(st.range);return st}
 if(st.from&&st.to&&(HIST.range!=='custom'||st.from!==HIST.from||st.to!==HIST.to)){
  if(!customErr(st.from,Math.min(st.to,Date.now()))){DT.from=st.from;DT.to=st.to;applyCustom();return st}
  /* a link range huddle cannot show leaves the link; the page keeps the current range */
  const c=HIST.range==='custom';st.range=c?'':HIST.range;st.from=c?HIST.from:0;st.to=c?HIST.to:0;lwrite(LV[page])}
 ldraw(id);
 return st}
/* applyRange keeps the hash of a started list in step with the time range (core.js calls this). */
function lsyncRange(){for(const e of Object.values(LV)){if(!document.getElementById(e.id))continue;
 const r=HIST.range==='custom'?'':HIST.range,f=HIST.range==='custom'?HIST.from:0,t=HIST.range==='custom'?HIST.to:0;
 if(e.st.range===r&&e.st.from===f&&e.st.to===t)continue;
 e.st.range=r;e.st.from=f;e.st.to=t;lwrite(e)}}
function lwire(){
 if(LWIRED)return;LWIRED=true;
 document.addEventListener('click',e=>{const t=e.target;if(!t||!t.closest)return;
  if(!t.closest('.lvals')&&!t.closest('[data-lo]')&&!t.closest('[data-lx]')&&!t.closest('[data-lrm]')&&!t.closest('[data-lclear]'))lcloseVals();
  const ls=t.closest('[data-lsheet]');if(ls){lsheetOpen(ls.dataset.lsheet);return}
  if(t.closest('[data-lsx]')){lsheetClose();return}
  const lfc=t.closest('[data-lfacet]');if(lfc){if(!LSO)return;LSO.facet=lfc.dataset.lfacet||null;
   ldrawSheet(LSO.id,LSO.facet?'[data-lo]':'[data-lfacet]');return}
  const lx=t.closest('[data-lx]');if(lx){lfilter(lx.dataset.lx,'out');return}
  const lo=t.closest('[data-lo]');if(lo){lfilter(lo.dataset.lo,'in');return}
  const rm=t.closest('[data-lrm]');if(rm){lunfilter(rm.dataset.lrm);return}
  const cl=t.closest('[data-lclear]');if(cl){const e=LV[page];if(!e)return;lclear(e.st);ldraw(e.id);lset(e.id)}
 });
 document.addEventListener('input',e=>{const q=e.target.closest&&e.target.closest('[data-lq]');if(!q)return;
  const en=lfind(q.dataset.lq);if(!en)return;en.st.q=q.value;lset(en.id)});
 document.addEventListener('keydown',e=>{if(e.key==='Escape'){lcloseVals();if(LSO)lsheetClose()}})}
