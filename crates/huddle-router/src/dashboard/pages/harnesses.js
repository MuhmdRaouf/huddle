let HARN_OPEN=false;
document.addEventListener('toggle',e=>{if(e.target.dataset&&e.target.dataset.keep==='harn-nf')HARN_OPEN=e.target.open},true);
const HARN_FLAGS_NOTE='huddle has not run this tool with the options it passes; /huddle:setup <id> --smoke proves them';
const HARN_REPORT_NOTE='How huddle reads the answer. structured: a checked format. extracted: pulled out of the last message. plain text: the tool\'s own words.';
const harnNotInstalled=()=>NOTI.length?`<details class="fold nf" data-keep="harn-nf"${HARN_OPEN?' open':''}><summary>Not installed (${NOTI.length}) <span class="faint">${NOTI.map(h=>esc(h.name)).join(', ')}</span></summary><div class="card list">${NOTI.map(h=>`<div class="li"><div class="grow"><b class="fw5">${esc(h.name)}</b> <span class="mono faint">${esc(h.id)}</span></div></div>`).join('')}</div></details>`:'';
PAGES.harnesses={title:'Harnesses',after:()=>getState(),body:()=>{const c=k=>k==='all'?INST.length:INST.filter(h=>h.st===k).length;
 return head('Harnesses','A harness takes jobs when it is installed. A broken one may fail inside the job.',reg('harn-f',()=>seg('harn',[['all','All installed',c('all')],['ready','Ready',c('ready')],['broken','Broken',c('broken')]],F.harn))+cmd('/huddle:setup'))+
 `<div class="card t">${reg('harn-n',()=>`<div class="sh"><h2>Installed (${INST.length})</h2></div>`)}${reg('harn',()=>table('harn',[
  {k:'name',label:'Harness',v:h=>h.name,h:h=>`<div class="ct">${esc(h.name)}</div><div class="cs">${esc(h.id)}</div>${h.flags==='checked'?'':`<div class="cs faint" title="${esc(HARN_FLAGS_NOTE)}">flags not yet run</div>`}`},
  {k:'st',label:'Status',v:h=>h.st==='ready'?0:1,h:h=>h.st==='ready'?pill('ok','Ready'):pill('bad','Broken')},
  {k:'ver',label:'Version or reason',v:h=>h.why||h.ver,h:h=>h.why?`<span class="err-small">${esc(h.why)}</span>`:h.ver?`<span class="mono">${esc(h.ver)}</span>`:NA},
  {k:'bin',label:'Binary',v:h=>h.bin,h:h=>h.bin?`<span class="mono muted wrap binp">${esc(tilde(h.bin))}</span>`:NA},
  {k:'report',label:'Report',t:HARN_REPORT_NOTE,v:h=>h.report,h:h=>h.report?`<span class="muted">${esc(h.report)}</span>`:NA},
  {k:'access',label:'Access',h:h=>h.access.length?`<span class="access">${h.access.map(a=>`<span>${esc(a)}</span>`).join('')}</span>`:NA},
  {k:'jobs',label:'Running jobs',num:1,v:h=>h.jobs,h:h=>h.jobs||'<span class="faint">0</span>'}
 ],INST.filter(h=>F.harn==='all'||h.st===F.harn),{sort:{k:'st',d:1},stack:1,empty:HARN.state==='checking'?checking():INST.length?'No harness matches this filter':`No harness is installed. ${cmd('/huddle:setup')}`}))}<div class="legendrow">${reg('harn-chk',()=>`<span><b>Last checked</b> ${HARN.checked!=null?`${clock(HARN.checked)} (${ago(HARN.checked)})`:'not yet'}</span>`)}</div><div class="legendrow"><span><b>Access</b> what a job may do: readonly, exec, write</span><span><b>Report</b> how huddle reads the answer: structured, extracted or plain text</span></div></div>`+reg('harn-nf',harnNotInstalled)}};

const wirePill=(on,label)=>WIRE.state==='checking'||on==null?`<span class="muted">Checking…</span>`:pill(on?'ok':'bad',label);
