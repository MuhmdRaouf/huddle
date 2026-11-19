let saved='system';try{saved=localStorage.getItem('huddle-admin-theme')||'system'}catch(e){}
setTheme(saved);update({});
renderRangeBar();renderRefBar();renderRefNow();renderTzBar();loadMeta();
loadHistory();getState();RF.start();
/* scroll does not bubble: one capture listener marks every .tbl as its scroll position moves */
document.addEventListener('scroll',e=>{const t=e.target;if(t&&t.classList&&t.classList.contains('tbl'))markScroll(t)},{capture:true,passive:true});
