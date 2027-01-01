"use strict";
// QwkChat's page for phones and other PCs. Each device has a chat of its own there (the PC's window doesn't follow), and
// the page keeps nothing: no storage, no outside addresses. The chat comes as JSON from api/state (a long poll); only rows that changed are drawn again.
const $=id=>document.getElementById(id);
let version=0,chat=null,shown=[],stick=true,openT=new Set(),sheet=null,editing=null,rec=null,view=null;
const touch=matchMedia("(pointer:coarse)").matches;
// (the same drawings as the window's, from ui/icons)
const P={back:'<path d="M12.500 4.500L7 10l5.500 5.500"/>',folder:'<path d="M3 6.300c0-.9.700-1.600 1.600-1.600h3l1.700 1.900h6.100c.9 0 1.600.7 1.600 1.600v5.900c0 .9-.7 1.600-1.600 1.600H4.600c-.9 0-1.600-.7-1.600-1.600z"/>',sliders:'<path d="M3 6.500h7.500M15 6.500h2M3 13.500h2M9.500 13.500H17"/><circle cx="12.700" cy="6.500" r="2.100"/><circle cx="7.300" cy="13.500" r="2.100"/>',sun:'<circle cx="10" cy="10" r="3.400"/><path d="M10 2.800v1.400M10 15.800v1.400M2.800 10h1.400M15.800 10h1.400M4.900 4.900l1 1M14.100 14.100l1 1M4.900 15.100l1-1M14.100 5.900l1-1"/>',plus:'<path d="M10 4v12M4 10h12"/>',up:'<path d="M10 16V4.5M5 9.2 10 4.2l5 5"/>',stop:'<rect x="5" y="5" width="10" height="10" rx="2" fill="currentColor" stroke="none"/>',clip:'<path d="M15.5 9.5l-5.8 5.8a3.6 3.6 0 0 1-5.1-5.1l6.2-6.2a2.4 2.4 0 0 1 3.4 3.4l-6 6a1.2 1.2 0 0 1-1.7-1.7l5.5-5.5"/>',mic:'<path d="M10 2.8a2.4 2.4 0 0 1 2.4 2.4v4.4a2.4 2.4 0 0 1-4.8 0V5.2A2.4 2.4 0 0 1 10 2.8zM4.8 9.6a5.2 5.2 0 0 0 10.4 0M10 14.8v2.6"/>',globe:'<circle cx="10" cy="10" r="6.8"/><path d="M3.4 8h13.2M3.4 12h13.2M10 3.2c-1.9 2-2.8 4.3-2.8 6.8s.9 4.8 2.8 6.8c1.9-2 2.8-4.3 2.8-6.8S11.9 5.2 10 3.2z"/>',pic:'<path d="M3 4h14v12H3z M3 13.500l4-4 3.500 3.500 2.500-2.500 4 4"/><circle cx="12.800" cy="7.300" r="1.100"/>',speak:'<path d="M3.5 7.5h2.8L10 4.3c.5-.4 1.2 0 1.2.6v10.2c0 .6-.7 1-1.2.6l-3.7-3.2H3.5c-.6 0-1-.4-1-1v-3c0-.6.4-1 1-1z" fill="currentColor" stroke="none"/><path d="M13.6 7.2a4 4 0 0 1 0 5.6M15.6 5.2a6.8 6.8 0 0 1 0 9.6"/>',play:'<path d="M6 4.2v11.6c0 .6.7 1 1.2.7l9-5.8c.5-.3.5-1 0-1.3l-9-5.8C6.7 3.2 6 3.6 6 4.2z" fill="currentColor" stroke="none"/>',copy:'<rect x="7" y="7" width="9.5" height="9.5" rx="2"/><path d="M13 7V5.2c0-.9-.7-1.7-1.7-1.7H5.2c-.9 0-1.7.7-1.7 1.7v6.1c0 .9.7 1.7 1.7 1.7H7"/>',again:'<path d="M15.8 10a5.8 5.8 0 1 1-1.7-4.1l1.7 1.7M15.8 3.9v3.7h-3.7"/>',edit:'<path d="M12.6 4.4l3 3L7.3 15.7l-3.6.6.6-3.6zM11 6l3 3"/>',right:'<path d="M7.5 5l5 5-5 5"/>',chev:'<path d="M5 7.5l5 5 5-5"/>',fold:'<path d="M16.800 3.200L11.900 8.100M11.900 4.200v3.900h3.900M3.200 16.800l4.900-4.900M8.100 15.800v-3.900H4.200"/>',trash:'<path d="M3.5 5.5h13M8 5.5V4c0-.6.4-1 1-1h2c.6 0 1 .4 1 1v1.5M5.2 5.5l.7 10.2c0 .7.6 1.3 1.3 1.3h5.6c.7 0 1.3-.6 1.3-1.3l.7-10.2"/>',talk:'<path d="M3 8.5v3M6.5 6v8M10 3.5v13M13.5 6v8M17 8.5v3"/>',menu:'<path d="M3.2 5h13.6M3.2 10h13.6M3.2 15h8.6"/>',chat:'<path d="M4 5.5c0-1 .8-1.8 1.8-1.8h8.4c1 0 1.8.8 1.8 1.8v6c0 1-.8 1.8-1.8 1.8H9l-3.4 2.8v-2.8h0c-1 0-1.6-.8-1.6-1.8z"/>',agent:'<g><circle cx="10" cy="7" r="3.2"/><path d="M3.8 17c.7-3.2 3.2-5 6.2-5s5.5 1.8 6.2 5"/></g>',laptop:'<rect x="4" y="4" width="12" height="8.600" rx="1.800"/><path d="M2.200 15.800h15.600"/>',lock:'<rect x="4.5" y="9" width="11" height="8" rx="2"/><path d="M7 9V6.5a3 3 0 0 1 6 0V9"/>',save:'<path d="M10 3.5v8.7M6.4 8.8l3.6 3.6 3.6-3.6M4 15.8h12"/>',down:'<path d="M10 4v11.500M5 10.800l5 5 5-5"/>',check:'<path d="M4.200 10.500l3.800 3.800 7.800-8.200"/>',plug:'<path d="M7 2.800v4M13 2.800v4M5 6.800h10v2.700a5 5 0 0 1-10 0zM10 14.500v3"/>',phone:'<rect x="6" y="2.800" width="8" height="14.400" rx="1.800"/><path d="M9 14.600h2"/>',more:'<g fill="currentColor" stroke="none"><circle cx="4.500" cy="10" r="1.500"/><circle cx="10" cy="10" r="1.500"/><circle cx="15.500" cy="10" r="1.500"/></g>',x:'<path d="M5.500 5.500l9 9M14.500 5.500l-9 9"/>',mask:'<path d="M3.500 5.500c4 1.300 9 1.300 13 0v4.300c0 4-3 6.700-6.500 6.700S3.500 13.800 3.500 9.800z"/><path d="M6.800 9.200h1.600M11.600 9.200h1.600M7.600 12.300c1.500 1.300 3.300 1.300 4.800 0"/>',pin:'<path d="M7.500 3.500h5l-.7 5 2.700 2.700H5.500l2.700-2.700zM10 11.200v5.300"/>',think:'<path d="M7.800 14.200h4.400M8.500 17h3M7.800 14.200c0-1.200-.3-1.800-1-2.500a4.700 4.700 0 1 1 6.400 0c-.7.7-1 1.300-1 2.500"/>',out:'<path d="M8 4.500H5.300A1.300 1.300 0 0 0 4 5.800v8.900A1.300 1.300 0 0 0 5.300 16h8.900a1.300 1.300 0 0 0 1.300-1.300V12M11.500 4H16v4.500M15.700 4.300L9.500 10.500"/>'};
const icon=n=>{const t=document.createElement("template");t.innerHTML='<svg viewBox="0 0 20 20" aria-hidden="true">'+P[n]+"</svg>";return t.content.firstChild};
function el(tag,cls,...kids){const e=document.createElement(tag);if(cls)e.className=cls;e.append(...kids.filter(k=>k!==null&&k!==undefined&&k!==""));return e}
function button(cls,label,ic,fn){const b=el("button",cls,ic?icon(ic):null);b.type="button";b.setAttribute("aria-label",label);b.title=label;b.onclick=fn;return b}
const safeUrl=u=>/^(https?:\/\/|mailto:)/i.test(u)?u:null,img=id=>"api/img?id="+id;
const darkNow=matchMedia("(prefers-color-scheme:dark)");let lastColors=null;function colorsNow(){const c=chat&&chat.colors||lastColors;if(!c)return;lastColors=c;const o=c[darkNow.matches?"dark":"light"];const h=document.documentElement;for(const k in o)h.style.setProperty(/^--(bg|card|code)$/.test(k)?k+"0":k,o[k]);h.classList.toggle("temp",!!chat&&chat.mode==="Temporary");for(const m of document.querySelectorAll("meta[name=theme-color]"))m.content=getComputedStyle(document.body).backgroundColor}darkNow.addEventListener("change",colorsNow);
async function post(path,body,type,name){const o={method:"POST",headers:{"X-QC":"1"},credentials:"same-origin"};if(body!==undefined){o.body=type?body:JSON.stringify(body);o.headers["Content-Type"]=type||"application/json";if(name)o.headers["X-Name"]=encodeURIComponent(name)}
 try{const r=await fetch(path,o);if(r.status===401)showPair(await r.clone().json().catch(()=>({})));return r}catch(e){note("Can't reach the PC.");return new Response(null,{status:503})}}
const set=o=>post("api/settings",o);
let noteT;function note(t){$("note").hidden=!t;$("note").firstElementChild.textContent=t||"";clearTimeout(noteT);if(t&&!editing)noteT=setTimeout(()=>note(""),6000);foot()}

// ---- sound: one at a time, on this device -------------------------------------------------------------------------
const snd=new Audio();let playing=null;
snd.onended=snd.onerror=()=>{playing=null;marks();talking()};
// a phone only plays what follows a tap: a tap that may lead to sound opens the way for it
let ear=null,free=false;
function unlock(){try{if(navigator.audioSession)navigator.audioSession.type=live?"play-and-record":"playback"}catch(e){}
 if(!ear)ear=new(window.AudioContext||window.webkitAudioContext)();if(ear.state!=="running")ear.resume().catch(()=>{});
 if(!free&&snd.paused){free=true;snd.src="api/silence";snd.play().catch(()=>{free=false})}}
function play(id){if(playing===id){snd.pause();playing=null}else{hush();playing=id;snd.src=img(id);snd.play().catch(()=>{playing=null;marks();talking();note("Tap the speaker to hear it.")})}marks();talking()}
// a reply that's read here comes as one stream while it's still being made. Its pieces are laid end to end on the sound
// card's own clock, so there's no gap between them; if the voice can't keep up, it waits for a little more each time
let voice={turn:0},over=0;
function follow(){const s=chat&&chat.say;if(!s){if(voice.turn&&!voice.all)quiet();return}if(s.turn===voice.turn||s.turn<=over)return;quiet();speakAs(s.turn)}
function quiet(){const v=voice;if(!v.turn)return;over=Math.max(over,v.turn);voice={turn:0};v.off.abort();clearTimeout(v.end);for(const s of v.on){s.onended=null;try{s.stop()}catch(e){}}}
async function speakAs(turn){const v=voice={turn,off:new AbortController(),on:new Set(),wait:[],held:0,need:.6,at:0,going:false,all:false,end:0};if(!ear)try{ear=new(window.AudioContext||window.webkitAudioContext)()}catch(e){return}
 try{const r=await fetch("api/sound?turn="+turn,{credentials:"same-origin",signal:v.off.signal});if(!r.ok||!r.body)throw 0;const rd=r.body.getReader();let b=new Uint8Array(0);
  for(;;){const{value,done}=await rd.read();if(voice!==v)return;if(done)break;const n=new Uint8Array(b.length+value.length);n.set(b);n.set(value,b.length);b=n;
   for(;;){if(b.length<4)break;const len=new DataView(b.buffer,b.byteOffset).getUint32(0,true);if(b.length<4+len)break;piece(v,b.slice(4,4+len));b=b.slice(4+len)}}}
 catch(e){if(voice!==v)return}
 v.all=true;lay(v,true);const rest=v.going?Math.max(0,v.at-ear.currentTime):0,fin=()=>{if(voice!==v)return;if(ear.state!=="running"||ear.currentTime<v.at-.03){v.end=setTimeout(fin,150);return}over=Math.max(over,turn);voice={turn:0};ended=performance.now();post("api/heard",{turn});talking()};v.end=setTimeout(fin,rest*1000+40)}
let ended=0;
// one piece: a WAV file with 16-bit samples
function piece(v,w){const d=new DataView(w.buffer,w.byteOffset,w.length),ch=d.getUint16(22,true)||1,rate=d.getUint32(24,true)||24000,n=Math.floor((w.length-44)/2/ch);if(n<1)return;const f=new Float32Array(n);for(let i=0;i<n;i++)f[i]=d.getInt16(44+i*2*ch,true)/32768;v.rate=rate;v.wait.push(f);v.held+=n/rate;lay(v,false)}
function lay(v,last){if(!v.held)return;const now=ear.currentTime;
 // (it ran dry: gather more than last time before going on)
 if(v.going&&v.at<now+.02){v.going=false;v.need=Math.min(3,v.need*1.7)}
 if(!last&&v.held<(v.going?.7:v.need))return;const n=v.wait.reduce((a,f)=>a+f.length,0),b=ear.createBuffer(1,n,v.rate),c=b.getChannelData(0);let at=0;for(const f of v.wait){c.set(f,at);at+=f.length}v.wait=[];v.held=0;
 const s=ear.createBufferSource();s.buffer=b;s.connect(ear.destination);if(!v.going){v.going=true;v.at=now+.05}s.start(v.at);v.at+=b.duration;v.on.add(s);s.onended=()=>v.on.delete(s);talking()}
function listen(i){unlock();if(playing){snd.pause();playing=null}post("api/listen",{n:i})}
// everything that is being read here, or about to be, stops: also on the PC, which makes the sound
function hush(){if(playing){snd.pause();playing=null}if(chat&&(chat.say||chat.reading>=0||voice.turn))post("api/listen",{n:-1});quiet();marks();talking()}
// while something is made or read: what, and how to stop it
function talking(){const reads=!!chat&&(chat.reading>=0||!!voice.turn),blocked=!!voice.turn&&voice.going&&!!ear&&ear.state!=="running",making=reads&&!voice.going,on=!!chat&&(reads||playing!==null||!!live);$("talk").hidden=!on;if(!on)return;
 $("talk").firstChild.textContent=blocked?"Ready to play":making?"Making the sound…":reads||playing!==null?"Speaking":live.said?"Listening…":live.busy?"One moment…":"Say something";
 $("talkplay").hidden=!blocked;$("talkstop").hidden=!(reads||playing!==null);$("talkoff").hidden=!(chat.aloud||chat.talk)}
function marks(){for(const b of document.querySelectorAll("[data-snd]")){const on=b.dataset.snd===playing;b.replaceChildren(icon(on?"stop":"play"))}
 for(const b of document.querySelectorAll("[data-row]")){const on=!!chat&&chat.reading===+b.dataset.row;b.classList.toggle("on",on);b.replaceChildren(icon(on?"stop":"speak"))}}
// ---- the chat ----------------------------------------------------------------------------------------------------
function copy(text,b){const ok=()=>{b.replaceChildren(icon("check"));setTimeout(()=>b.replaceChildren(icon("copy")),1200)};
 if(navigator.clipboard&&isSecureContext){navigator.clipboard.writeText(text).then(ok,()=>note("Couldn't copy."));return}
 const t=el("textarea");t.value=text;t.style.position="fixed";t.style.opacity="0";document.body.append(t);t.select();document.execCommand("copy")?ok():note("Couldn't copy.");t.remove()}
const got=new Map();let ratio=0;
function picture(id,alt){const i=el("img");i.alt=alt;const has=got.get(id);i.onload=()=>{i.style.aspectRatio="";if(stick)bottom()};if(has){i.src=has;return i}
 // (it holds its place until it's there, so nothing jumps)
 if(ratio)i.style.aspectRatio=ratio;fetch(img(id)).then(r=>r.ok?r.blob():null).then(b=>{if(!b)return;if(!got.has(id))got.set(id,URL.createObjectURL(b));i.src=got.get(id)}).catch(()=>{});return i}
function forgetPictures(){for(const u of got.values())URL.revokeObjectURL(u);got.clear();ratio=0}
function pics(ids,alt,row){if(!ids||!ids.length)return null;return el("div","pics",...ids.map((id,k)=>{const b=el("button",null,picture(id,alt));b.type="button";b.setAttribute("aria-label","Look at the picture");b.onclick=()=>look(id,alt,row,k);return b}))}
// the picture so far: one image whose content changes, never the row around it
function drawing(){const im=el("img","draw");im.alt="The picture so far";redraw(im);return im}
function redraw(im){const v=chat.preview;if(!v||im.dataset.v===String(v))return;im.dataset.v=v;const n=new Image();n.onload=()=>{if(n.naturalWidth){ratio=n.naturalWidth/n.naturalHeight;im.style.aspectRatio=ratio}im.src=n.src;if(stick)bottom()};n.src="api/preview?v="+v}
function fold(key,label,text,cls){const d=el("details",cls,el("summary",null,icon("right"),label),el("div","thought",text));d.open=openT.has(key);
 d.ontoggle=()=>{d.open?openT.add(key):openT.delete(key)};
 // (folding from far down keeps the reader where the thought was)
 d.firstChild.addEventListener("click",()=>{if(d.open&&d.getBoundingClientRect().top<$("log").getBoundingClientRect().top)requestAnimationFrame(()=>d.scrollIntoView({block:"start"}))});return d}
function html(h){const d=el("div","md");d.innerHTML=h;
 for(const a of d.querySelectorAll("a")){if(!safeUrl(a.getAttribute("href")||""))a.removeAttribute("href");else{a.rel="noopener noreferrer";a.target="_blank"}}
 for(const p of d.querySelectorAll("pre")){const w=el("div","pre"),b=button(null,"Copy the code","copy",()=>copy(p.textContent,b)),lang=((p.querySelector("code")||p).className.match(/language-(python3?|py|bash|sh|shell|powershell|ps1|pwsh|bat|cmd)$/i)||[])[1];p.replaceWith(w);w.append(p,b);if(lang&&isOwn&&own&&own.run)w.append(button("run","Run it on the PC","play",async()=>{if(await sure("Run this code on your PC? Read it first.","Run it",false))mine({do:"run",code:p.textContent,lang})}))}
 for(const t of d.querySelectorAll("table")){const w=el("div","scroll");t.replaceWith(w);w.append(t)}return d}
function sentClip(m){const b=el("button","clip mine"),ic=el("i");if(m.sound){ic.dataset.snd=m.sound;b.onclick=()=>play(m.sound)}else ic.append(icon("pic"));b.type="button";
 b.append(ic,...m.pics.slice(0,3).map(id=>{const im=el("img");im.src=img(id);im.alt="";return im}),el("span",null,el("b",null,m.name),el("small",null,m.label)));return b}
function row(r,i,last){
 const old=r.faded?" old":"";
 if(r.role==="user"){const d=el("div","u"+old,pics(r.images,"Your picture",i),...(r.media||[]).map(sentClip),...(r.files||[]).map(f=>el("div","small",f.name+" · "+f.label)),r.text?el("div","bub",r.text):null);
  if(r.aside)d.append(el("div","small",r.aside+" · not sent to the model"));
  else if(!r.faded&&(r.text||(r.media||[]).length)&&!chat.streaming){const c=button(null,"Copy","copy",()=>copy(r.text,c));d.append(el("div","acts",c,button(null,"Edit and send again","edit",()=>edit(i,r.text))))}
  return d}
 if(r.role==="sub"){const k="w"+i,d=el("details","work"+old,el("summary",null,r.streaming?el("i","spin"):icon("right"),r.label));d.open=!!r.ask||openT.has(k);d.ontoggle=()=>{d.open?openT.add(k):openT.delete(k)};
  const b=el("div","in");if(r.ask)d.querySelector("summary").lastChild.textContent=r.ask_title+"?";if(r.task)b.append(el("small",null,r.change?"Change":r.code?"Code":"Task"),el(r.code?"pre":"div",r.code?null:"thought",r.task));if(r.thinking)b.append(el("small",null,"Thinking"),el("div","thought",r.thinking));if(r.html)b.append(el("small",null,r.change?"Result":r.code?"Output":"Answer"),html(r.html));d.append(b);
  if(r.ask){const go=(t,yes,c)=>{const x=el("button",c,t);x.type="button";x.onclick=()=>{for(const y of x.parentNode.children)y.disabled=true;post("api/allow",{ask:r.ask,yes})};return x};b.append(el("div","ask",go("Allow",true,"yes"),go("Don't",false)))}
  if(!r.ask&&chat.run_ask===i&&isOwn){d.open=true;d.querySelector("summary").lastChild.textContent=(r.ask_title||"Run this code")+"?";const go=(t,yes,c)=>{const x=el("button",c,t);x.type="button";x.onclick=()=>{for(const y of x.parentNode.children)y.disabled=true;mine({do:"allow",row:i,yes})};return x};b.append(el("div","ask",go("Allow",true,"yes"),go("Don't",false)))}
  if(r.undo&&isOwn){const x=el("button",null,"Undo");x.type="button";x.onclick=()=>{x.disabled=true;mine({do:"undo",row:i})};b.append(el("div","ask",x))}
  return r.note?el("div",null,d,el("div","warn",r.note)):d}
 if(r.role==="tool"){if(!r.links.length)return r.text?el("div","small"+old,r.text):null;
  return el("div","src"+old,el("span","small","Sources"),...r.links.map((l,k)=>{const a=el("a",null,(k+1)+". "+(l.title||l.url));const u=safeUrl(l.url);if(u){a.href=u;a.rel="noopener noreferrer";a.target="_blank"}return a}))}
 const d=el("div","a"+old);
 if(r.aside)d.append(el("div","small",r.aside+" · not sent to the model"));
 if(r.speaker)d.append(el("div","who",r.speaker));
 if(r.thinking)d.append(fold(i,r.thinking_label,r.thinking));
 const p=pics(r.images,"Picture made here",i);if(p){d.append(p);if(chat.can_change&&!chat.streaming&&!chat.guest)d.append(el("div","acts",button(null,"Change this picture","edit",()=>{post("api/change",{n:i,k:r.images.length-1});if(chat.compose==="chat"&&!$("input").value.trim())$("input").value="/image ";$("input").focus();grow()}),isOwn&&chat.compose==="picture"?button(null,"Delete this picture","trash",async()=>{if(await sure("Delete this picture for good?","Delete"))mine({do:"made-delete",n:i,k:r.images.length-1})}):null))}
 if(r.clip){const id=r.clip.id,ic=el("i");ic.dataset.snd=id;const b=el("button","clip",ic,"Play · "+r.clip.label);b.type="button";b.onclick=()=>play(id);d.append(b)}
 if(r.html)d.append(html(r.html));
 if(r.search)d.append(el("div","small",r.search));
 if(r.drawing&&chat.preview)d.append(drawing());
 if(r.streaming&&!r.html)d.append(el("div","dots",el("i"),el("i"),el("i")));
 if(r.note)d.append(el("div","warn",r.note));
 if(r.html&&!r.streaming&&!r.aside){const c=button(null,"Copy","copy",()=>copy(d.querySelector(".md").innerText,c)),a=el("div","acts",c);
  if(chat.can_speak){const s=button(null,"Listen here","speak",()=>listen(i));s.dataset.row=i;a.append(s)}
  if(last&&!chat.streaming&&chat.compose==="chat")a.append(button(null,"Answer again","again",()=>post("api/again",{n:i})));
  if(r.stats)a.append(el("span",null,r.stats));d.append(a)}
 return d.childNodes.length?d:null}
// ---- the Pictures and Speech pages: what was made, newest first --------------------------------------------------------
const made=()=>chat.rows.map((r,i)=>({r,i})).filter(x=>x.r.role==="assistant").reverse();
const askOf=i=>{for(let k=i-1;k>=0;k--)if(chat.rows[k].role==="user")return chat.rows[k].text.replace(/^\/(image|speak)\s+/,"").replace(/^(--\w+(\s+("[^"]*"|[^\s-]\S*))?\s+)+/,"");return""};
function gallery(){const g=el("div","gal");for(const {r,i} of made()){if(r.drawing||(r.streaming&&!r.images.length)){const t=el("div","tile busy");if(chat.preview)t.append(drawing());else t.append(el("i","spin"));t.append(el("small",null,askOf(i)));g.append(t)}
  r.images.map((id,k)=>({id,k})).reverse().forEach(({id,k})=>{const b=el("button","tile",picture(id,askOf(i)));b.type="button";b.setAttribute("aria-label","Look at the picture");b.onclick=()=>look(id,askOf(i),i,k);g.append(b)});
  if(!r.images.length&&!r.streaming&&!r.drawing&&r.note)g.append(el("div","tile gone",el("small",null,r.note)))}return g}
function clipCards(){const d=el("div","cards");for(const {r,i} of made()){const t=askOf(i),c=el("div","card2",el("div","t",t));if(r.clip){const ic=el("i");ic.dataset.snd=r.clip.id;const b=el("button","clip",ic,r.clip.label);b.type="button";b.onclick=()=>play(r.clip.id);
   const s=el("a","tb","Save");s.href=img(r.clip.id);s.download="speech.wav";c.append(el("div","acts",b,s,isOwn?button(null,"Say it again","again",()=>mine({do:"made-again",n:i})):null,isOwn?button(null,"Delete","trash",async()=>{if(await sure("Delete this clip for good?","Delete"))mine({do:"made-delete",n:i,k:0})}):null))}
  else c.append(el("div","small",r.note||"Making it…"));d.append(c)}return d}
// ---- a page with nothing in it: the logo's character and what it's at, as in the window. It keeps still; its things
// come and go by fading, and when it's needed at another place it glides there.
const bars=(l,h,c)=>l.map(([x,y,w],k)=>'<rect class="ln l'+k+'" x="'+x+'" y="'+y+'" width="'+w+'" height="'+h+'" rx="'+h/2+'" fill="'+(c[k]||c[0])+'"/>').join("");
const NOTE='<ellipse cx="6.800" cy="15" rx="3" ry="2.400"/><path d="M9.200 15V4c.6 2.300 4.600 2.600 4.800 6.200" fill="none" stroke-width="1.800" stroke-linecap="round" stroke-linejoin="round"/>';
const BACK={
 chat:'<rect class="card" x="2" y="6" width="66" height="42" rx="14"/><g class="wait"><circle cx="21" cy="27" r="3.700"/><circle cx="35" cy="27" r="3.700"/><circle cx="49" cy="27" r="3.700"/></g><g class="say"><rect x="13" y="18.500" width="43" height="5.500" rx="2.750"/><rect x="13" y="30" width="28" height="5.500" rx="2.750"/></g>',
 computer:'<rect class="s1" x="36" y="76" width="14" height="16"/><rect class="s2" x="22" y="91" width="42" height="5" rx="2.500"/><rect class="scr" x="1.500" y="15.500" width="83" height="60" rx="9"/>'+bars([[11,25,34],[19,33.8,42],[27,42.6,28],[19,51.4,36],[11,60.2,22]],4.2,["#aeb6ee","#a7d3c0","#e8cfa0","#aeb6ee","#aeb6ee"]),
 write:'<rect class="paper" x="4" y="12" width="68" height="88" rx="8"/><path d="M15 34h46M15 51h46M15 68h46M15 85h46" stroke="#0000001a"/>'+bars([[15,27.5,44],[15,44.5,36],[15,61.5,44],[15,78.5,22]],4.2,["#8d86a6"])+'<g transform="translate(55 40) scale(1.050)"><path d="M34.500 1.800 Q36.500 .5 38 2 T38.200 5.500 L35 8.500 L31.500 5z" fill="#d9a9b0"/><path d="M31.500 5 L35 8.500 L10 33.500 L6.500 30z" fill="#e3c48d"/><path d="M6.500 30 L10 33.500 L3.500 36.500z" fill="#f1e3cd"/><path d="M5 33.200 L6.800 35 L3.500 36.500z" fill="#5a5666"/></g>',
 picture:'<path class="legs" d="M28 76L18 109M56 76L66 109"/><rect class="canvas" x="1.500" y="11.500" width="81" height="63" rx="7"/><g transform="translate(5 15) scale(.771)"><g class="ln l0"><rect width="96" height="72" rx="3" fill="#dcebf5"/><circle cx="30" cy="22" r="9" fill="#f6d794"/></g><path class="ln l1" d="M0 50 Q16 30 30 40 Q46 16 66 34 Q82 28 96 44 V60 H0z" fill="#b3a9dc"/><g class="ln l2"><path d="M0 52 Q26 42 52 53 T96 50 V69 Q96 72 93 72 H3 Q0 72 0 69z" fill="#a5cdb6"/><path d="M0 62 Q30 55 58 62 T96 60 V69 Q96 72 93 72 H3 Q0 72 0 69z" fill="#86b79c"/></g></g><g transform="translate(55 18) scale(1.150)"><path d="M36.500 2.500 Q39 1 38.500 4 L19.500 25 L15.500 21z" fill="#c2a27e"/><path d="M15.500 21 L19.500 25 L15.500 28.500 L11.500 24.500z" fill="#d4d3da"/><path d="M11.500 24.500 L15.500 28.500 C14 34 7 38 1 39 C3.500 34 6 27 11.500 24.500z" fill="#e8b79a"/></g>',
 speech:[[42,6,1.2],[10,26,1.5],[34,56,1.2]].map(([x,y,s],k)=>'<g class="nt n'+k+'"><g transform="translate('+x+" "+y+") scale("+s+')">'+NOTE+"</g></g>").join("")};
const FRONT={
 type:'<rect class="lid" x="40" y="63" width="84" height="43" rx="7"/><g class="wait key"><circle cx="72" cy="84.700" r="2.700"/><circle cx="82" cy="84.700" r="2.700"/><circle cx="92" cy="84.700" r="2.700"/></g><rect class="base" x="28" y="104.500" width="108" height="5" rx="2.500"/>',
 read:'<path d="M82 69L39 61.500V86L82 91z" fill="#fffdf8"/><path d="M82 69L125 61.500V86L82 91z" fill="#f1ece2"/><path class="b1" d="M82 73L36 66V103L82 110z"/><path class="b2" d="M82 73L128 66V103L82 110z"/>'};
const KINDS=["chat","computer","write","read","type"];let kind=Math.floor(Math.random()*5);
function scene(what){const d=el("div","scene");d.setAttribute("aria-hidden","true");const g=o=>Object.keys(o).map(k=>'<g class="th" data-k="'+k+'">'+o[k]+"</g>").join("");
 d.innerHTML='<svg viewBox="-3 -2 178 116"><mask id="ml" maskUnits="userSpaceOnUse" x="0" y="0" width="256" height="256"><rect width="256" height="256" fill="#fff"/><circle cx="122" cy="120" r="56" fill="#000"/><path d="M189.380 220.710L190.500 208.760Q185.520 208.300 184.990 203.230C184.340 188.660 160.450 186.430 157.110 200.620Q155.650 205.500 150.670 205.040L149.550 216.990Z" fill="#000"/></mask><g>'+g(BACK)+'</g><g class="bud"><g transform="scale(.5326)"><circle class="in" cx="88" cy="88" r="62"/><g class="body" transform="translate(-34 -32)" mask="url(#ml)"><circle cx="122" cy="120" r="82"/><path d="M197.800 114.700L204 204L114.900 195.700Z" stroke-width="12" stroke-linejoin="round"/></g><g class="lean"><g class="turn"><g class="lids"><g class="eyes"><rect x="57.500" y="61" width="19" height="38" rx="9.500"/><rect x="99.500" y="61" width="19" height="38" rx="9.500"/></g></g><path class="mouth" d="M78 113Q88 125 98 113"/><circle class="sing" cx="88" cy="117" r="10"/></g></g></g></g><g>'+g(FRONT)+"</g></svg>";
 d.show=k=>{d.dataset.at=k;for(const x of d.querySelectorAll(".th"))x.classList.toggle("on",x.dataset.k===k)};d.show(what);return d}
// one after another: the things go, the character moves, the next things come
setInterval(()=>{const d=document.querySelector(".scene");if(!d||document.hidden||!KINDS.includes(d.dataset.at))return;for(const x of d.querySelectorAll(".th"))x.classList.remove("on");setTimeout(()=>{if(!d.isConnected)return;kind=(kind+1)%5;d.dataset.at=KINDS[kind];setTimeout(()=>d.isConnected&&d.show(KINDS[kind]),1100)},1300)},60000);
function empty(){const temp=chat.mode==="Temporary",c=chat.compose,line=chat.guest?asks.invite?"Not saved. It runs on your friend's PC":"Yours alone, and never saved":temp?"Not saved, and wiped when it's closed":chat.folder?"New chat in “"+chat.folder+"”":"Saved on your PC";
 return el("div","empty",scene(c!=="chat"?c:temp?"hush":KINDS[kind]),el("b",null,c==="picture"?"Your pictures show up here":c==="speech"?"What it says shows up here":temp&&!chat.guest?"Just between us":"What's on your mind?"),el("span",null,icon(temp?"lock":chat.folder?"folder":"save"),line))}
// (an empty chat has nothing to follow: its picture stays in view)
const bottom=()=>{const l=$("log");l.scrollTop=chat&&!chat.rows.length?0:l.scrollHeight};
function render(){
 const box=$("rows"),none=!chat;$("input").disabled=none;
 if(none){shown=[];box.replaceChildren(el("div","empty",scene("hush"),el("b",null,"One moment…")));$("who").replaceChildren(el("span",null,el("b",null,"QwkChat")));$("who").disabled=true;$("talk").hidden=true;$("ring").hidden=$("new").hidden=$("menu").hidden=$("add").hidden=$("pill").hidden=$("mic").hidden=true;slide(false);if(path)leave();$("send").disabled=true;$("status").textContent="";return}
 colorsNow();$("menu").hidden=!!(chat.guest&&asks.invite);
 if(going){if(chat.chat_id===going.id&&performance.now()<going.till)return;going=null}
 const temp=chat.mode==="Temporary";whoBar();document.title=(chat.title?chat.title+" · ":"")+"QwkChat";
 if(chat.compose!=="chat"){const k=chat.compose+JSON.stringify(chat.rows)+isOwn+!!chat.preview;if(!shown.length||shown[0].k!==k){const e=chat.rows.length?(chat.compose==="picture"?gallery():clipCards()):empty();box.replaceChildren(e);shown=[{k,e}]}
  else for(const im of box.querySelectorAll(".draw"))redraw(im);around();return}
 for(const im of box.querySelectorAll(".draw"))redraw(im);
 const key=r=>{let k=keys.get(r);if(k===undefined)keys.set(r,k=JSON.stringify(r));return k};
 // rows: one that's the same as before keeps its elements (its pictures, its open thoughts, the selection)
 const list=[];if(chat.summary)list.push({k:"s"+chat.summary,f:()=>fold("sum","Earlier messages, compacted",chat.summary,"compact")});
 const lastA=chat.rows.findLastIndex(r=>r.role==="assistant"&&!r.aside);
 chat.rows.forEach((r,i)=>{list.push({k:key(r)+(r.streaming||r.role==="user"||i===lastA?chat.streaming:"")+(i===lastA)+chat.can_speak+isOwn+!!(own&&own.run)+(chat.run_ask===i)+(r.drawing?!!chat.preview:""),f:()=>row(r,i,i===lastA)});
  if(r.compacted)list.push({k:"c"+r.compacted,f:()=>fold("c"+i,"Compacted: the model gets this summary",r.compacted,"compact")})});
 if(!list.length)list.push({k:"empty"+chat.mode+chat.compose+chat.folder,f:empty});
 let same=0;while(same<shown.length&&same<list.length&&shown[same].k===list[same].k)same++;
 for(const s of shown.splice(same))s.e&&s.e.remove();
 for(const x of list.slice(same)){const e=x.f();if(e)box.append(e);shown.push({k:x.k,e})}
 if(stick)bottom();around()}
// what's around the rows
function around(){const temp=chat.mode==="Temporary";
 const full=chat.level||0,C=2*Math.PI*15;$("ring").hidden=!chat.context_used||chat.compose!=="chat";
 if(chat.context_used){$("ring").innerHTML='<svg viewBox="0 0 36 36"><circle class="t" cx="18" cy="18" r="15"/><circle class="v" cx="18" cy="18" r="15" stroke-dasharray="'+(C*Math.max(full,.004)).toFixed(1)+" "+C.toFixed(1)+'"/></svg>';$("ring").append(el("span",null,chat.context_text));$("ring").className="icon"+(full>.85?" hot":full>.7?" warm":"")}
 $("new").hidden=false;$("new").disabled=!chat.rows.length;const nl=temp?"Clear this chat":"New chat";$("new").setAttribute("aria-label",nl);$("new").title=nl;$("new").replaceChildren(icon(temp?"trash":"plus"));
 $("status").textContent=rec?"Listening… tap the microphone when you're done":chat.status;$("status").className=chat.streaming||chat.compacting||rec?"busy":"";
 lineUp();stageBar();$("att").replaceChildren(...chat.attachments.map((id,i)=>{const im=picture(id,"Attached picture");const x=el("button",null,"×");x.setAttribute("aria-label","Remove");x.onclick=()=>post("api/unattach",{n:i});return el("span",null,im,x)}),...(chat.clips||[]).map((c,i)=>{const x=el("button",null,"×");x.setAttribute("aria-label","Remove");x.onclick=()=>post("api/unclip",{n:i});return el("span","c",el("b",null,c.name),el("small",null,c.label),x)}));$("file").accept="image/*"+(chat.takes_sound?",audio/*":"")+(chat.takes_video?",video/*":"");
 $("input").placeholder=chat.compose==="picture"?(chat.attachments.length?"Say what to change…":"Describe a picture…"):chat.compose==="speech"?"What should it say?":chat.theater?"Direct the scene…":"Message…";
 $("add").hidden=chat.compose==="speech"||(chat.compose==="picture"&&!chat.can_attach)||!!chat.guest;$("mic").hidden=!chat.can_hear&&!chat.hears_itself;pill();if(sideOn)side();sendState();marks();talking();foot();
 follow();if(chat.banner!==banner){banner=chat.banner;if(banner)note(banner)}
 if(sheet)sheet()}
let banner="";const keys=new WeakMap();
// messages written while a reply was coming
function lineUp(){const q=chat.queue||[];$("line").replaceChildren(...(q.length&&chat.queue_waits?[el("small",null,"Waiting. Send them when you're ready.")]:[]),...q.map(x=>{const go=d=>()=>post("api/queue",{do:d,id:x.id});return el("div","q1",el("span",null,x.text||"Files",x.more&&x.text?el("small",null," +"+x.more):null),button(null,chat.streaming?"Send it now (stops this reply)":"Send it","up",go("now")),button(null,"Edit","edit",()=>{const i=$("input");i.value=x.text+(i.value.trim()?"\n"+i.value:"");go("edit")();i.focus();grow()}),button(null,"Cancel it","x",go("drop")))}))}
// at the top, as in the window: which model answers, and as whom
function whoBar(){const talk=chat.compose==="chat",can=chat.models.length>1||chat.agents.length>1||isOwn,w=$("who"),sub=chat.guest?"Guest":chat.mode==="Temporary"?"Private":[chat.folder,chat.agent_name==="Default"?"":chat.agent_name].filter(Boolean).join(" · ");
 w.disabled=!talk||!can;w.replaceChildren(...[el("span",null,el("b",null,talk?(chat.model_name||"Model"):chat.compose==="picture"?"Pictures":"Speech"),talk&&sub?el("small",null,sub):null),talk&&can?icon("chev"):null].filter(Boolean))}
// in the box: how much it thinks, and beside it what else a message can use. A button per topic, lit when it's on; the
// ones that don't fit are in the thinking button's menu
let noRoom=[];
function pill(){const talk=chat.compose==="chat",p=$("pill"),lvl=["","Default"].includes(chat.thinking)?"":chat.thinking;p.hidden=!!chat.guest||(!talk&&!isOwn);
 p.className=talk&&!lvl?"round":"";p.replaceChildren(...[talk?icon("think"):icon("sliders"),talk&&!lvl?null:el("b",null,talk?lvl:"Options")].filter(Boolean));p.setAttribute("aria-label",talk?"Thinking: "+(chat.thinking||"Default"):"Options");
 const q=$("quick"),l=!talk||chat.guest?[]:quicks().map(x=>{const b=el("button","icon"+(x.on?" lit":""),icon(x.ic));b.type="button";b.setAttribute("aria-label",x.name);if(x.fn)b.setAttribute("aria-pressed",!!x.on);b.onclick=()=>{if(x.open)return open(x.open);x.fn(!x.on);b.classList.toggle("lit",!x.on);tip(b,x.name,x.name+(x.on?" is off":" is on"));clearTimeout(tipT);tipT=setTimeout(untip,1300)};b.item=x;return b});
 q.replaceChildren(...l);noRoom=[];const bar=q.parentNode;while(l.length&&bar.scrollWidth>bar.clientWidth+1){const b=l.pop();b.remove();noRoom.push(b.item)}}
let tipT;
const quicks=()=>[{name:"Web search",ic:"globe",on:chat.search,help:"The model can search, and read pages it finds or you link.",fn:v=>set({search:v})},
 chat.can_create?{name:"Create",ic:"pic",on:chat.create,help:"The model can make pictures when you ask. Off: it can't make any by itself.",fn:v=>set({create:v})}:null,
 chat.can_speak?{name:"Audio",ic:"speak",on:chat.talk||chat.aloud,open:audioSheet}:null].filter(Boolean);
function speakHere(on){if(on)unlock();else{hush();if(chat.talk)converse(false)}set({aloud:on})}
function sendState(){const b=$("send"),stop=chat&&chat.streaming&&!(chat.compose==="chat"&&($("input").value.trim()||chat.attachments.length||(chat.clips||[]).length));b.className="icon "+(stop?"stop":"main");b.replaceChildren(icon(stop?"stop":"up"));b.setAttribute("aria-label",stop?"Stop":"Send");b.disabled=!stop&&(!chat||(chat.clips||[]).some(c=>c.working)||(!$("input").value.trim()&&!chat.attachments.length&&!(chat.clips||[]).length))}
const foot=()=>document.documentElement.style.setProperty("--foot",document.querySelector("footer").offsetHeight+"px");
function grow(){const t=$("input");t.style.height="auto";t.style.height=t.scrollHeight+"px";sendState();foot()}
function edit(i,text){editing=i;$("input").value=text;note("Editing: this replaces the message and all after it.");$("input").focus();grow()}
let sent=null;
async function send(){if(!chat)return;const t=$("input").value;if(chat.streaming&&!(chat.compose==="chat"&&(t.trim()||chat.attachments.length||(chat.clips||[]).length))){hush();post("api/stop");return}if((chat.clips||[]).some(c=>c.working))return note("Still reading the recording…");if(!t.trim()&&!chat.attachments.length&&!(chat.clips||[]).length)return;
 if(chat.aloud||chat.talk)unlock();stick=true;
 if(chat.compose!=="chat"&&isOwn){const ok=await mine(chat.compose==="picture"?{do:"make",prompt:t,...pg}:{do:"say",text:t});if(ok){$("input").value="";note("");grow();if(touch)$("input").blur()}return}
 const was=editing;if(!chat.streaming&&was===null&&t.trim()&&t[0]!=="/"&&!chat.attachments.length&&!(chat.clips||[]).length){$("input").value="";grow();sent=t;chat.rows=[...chat.rows,{role:"user",text:t,images:[],media:[],aside:""},{role:"assistant",images:[],aside:"",html:"",speaker:"",thinking:"",search:null,streaming:true,note:"",stats:""}];chat.streaming=true;chat.status="Sending…";render()}
 const r=await post("api/send",was===null?{text:t}:{text:t,replace:was});if(!r.ok&&!$("input").value)$("input").value=t;if(r.ok){$("input").value="";editing=null;note("");grow();if(touch)$("input").blur()}}

// ---- the sheet with this chat's options ---------------------------------------------------------------------------
// on a computer's screen the chats stay at the side, menus open at their buttons, and Settings is a window
const big=matchMedia("(min-width:900px)"),desk=()=>big.matches&&Math.min(screen.width,screen.height)>=600;
let at=null;addEventListener("click",e=>{const b=e.target.closest&&e.target.closest("button,.do");at=b&&!$("sheet").contains(b)?b.getBoundingClientRect():at},true);
function anchor(pop){const s=$("sheet"),d=desk(),r=at;s.classList.toggle("pop",d&&pop);s.classList.toggle("mid",d&&!pop);$("shade").classList.toggle("clear",d&&pop);s.style.cssText="";if(!d||!pop||!r)return;
 const w=document.documentElement.clientWidth,h=document.documentElement.clientHeight,W=350,right=r.left+r.width/2>w/2,x=Math.max(12,Math.min(w-W-12,right?r.right-W:r.left)),below=r.top<h/2;
 s.style.cssText="width:"+W+"px;left:"+x+"px;right:auto;"+(below?"top:"+(r.bottom+6)+"px;bottom:auto;max-height:"+(h-r.bottom-22)+"px":"top:auto;bottom:"+(h-r.top+6)+"px;max-height:"+(r.top-22)+"px")+";transform-origin:"+(right?"100%":"0")+" "+(below?"0":"100%")}
function open(f){$("sheet").classList.remove("card");anchor(true);sheet=()=>{const y=$("sheet").scrollTop,a=document.activeElement;if(a&&a.tagName==="SELECT"&&$("sheet").contains(a))return;$("sheetbody").replaceChildren(...f().filter(Boolean));$("sheet").scrollTop=y};$("shade").hidden=$("sheet").hidden=false;sheet()}
let onshut=null;
function shut(){sheet=null;untip();$("shade").hidden=$("sheet").hidden=true;const f=onshut;onshut=null;if(f)f()}
// an explanation sits under a (?): a tap opens it in place, another folds it
function ask(label,help){const b=el("button","q","?");b.type="button";b.setAttribute("aria-label","About "+label);b.onclick=e=>{e.preventDefault();e.stopPropagation();tipAt===label&&!$("tip").hidden?untip():tip(b,label,help)};return b}
// it floats beside its (?) and moves nothing; the next touch anywhere takes it away
let tipAt="",tipped=0;
function tip(b,label,help){const t=$("tip"),r=b.getBoundingClientRect(),w=document.documentElement.clientWidth;t.textContent=help;t.hidden=false;tipAt=label;tipped=performance.now();const W=t.offsetWidth,H=t.offsetHeight;
 t.style.left=Math.max(12,Math.min(w-W-12,r.left+r.width/2-W/2))+"px";t.style.top=(r.top-H-10>8?r.top-H-10:r.bottom+10)+"px";t.style.transformOrigin=(r.left+r.width/2-parseFloat(t.style.left))+"px "+(r.top-H-10>8?"100%":"0")}
function untip(){$("tip").hidden=true;tipAt=""}
for(const k of ["pointerdown","scroll","resize"])addEventListener(k,e=>{if($("tip").hidden||(k==="pointerdown"&&e.target.closest&&e.target.closest(".q"))||(k==="scroll"&&performance.now()-tipped<250))return;untip()},true);
const opt=(label,help)=>el("span","l",el("span",null,label,help?ask(label,help):null));
const group=(...k)=>{k=k.filter(Boolean);return k.length?el("div","group",...k):null},head=t=>el("h2",null,t);
function pick(label,ic,items,value,fn){const s=el("select");s.setAttribute("aria-label",label);for(const x of items){const o=el("option",null,x.name);o.value=x.id;s.append(o)}s.value=value;s.onchange=()=>{s.blur();fn(s.value)};return el("div",null,icon(ic),opt(label),s)}
function toggle(label,ic,help,on,fn){const c=el("input","tog");c.type="checkbox";c.checked=on;c.setAttribute("aria-label",label);c.onchange=()=>fn(c.checked);return el("label",null,icon(ic),opt(label,help),c)}
function act(label,help,ic,fn,bad){const b=el("button","do"+(bad?" bad":""),icon(ic),el("span",null,label));b.type="button";b.onclick=()=>{shut();fn()};return help?el("div","has",b,ask(label,help)):b}
function choose(ic,items,value,fn,then){return group(...items.map(x=>{const on=x.id===value,b=el("button","do"+(on?" on":""),icon(ic),el("span","l",x.name,x.note?el("small",null,x.note):null),on?icon("check"):null);b.type="button";b.setAttribute("aria-pressed",on);b.onclick=()=>{shut();if(!on)fn(x.id);if(then)then()};return b}))}
// one of a few, side by side
function few(items,value,fn,ic){const d=el("div","seg",...items.map(x=>{const b=el("button",x.id===value?"on":null,ic?icon(ic[x.name]||"chat"):null,x.name);b.type="button";b.setAttribute("aria-pressed",x.id===value);b.onclick=()=>{if(b.className==="on")return;for(const o of d.children)o.className="";b.className="on";fn(x.id)};return b}));return d}
// the top bar's sheet: the agent, then the models as the window's menu has them
const mineItem=k=>own&&own.chat&&own.chat.sections[0].items.find(i=>i.key===k);
const stageRow=()=>own&&own.stage?group(toggle("Theater","mask","Two agents talk with each other, and you direct.",own.stage.on,on=>mine({do:"stage",key:"on",value:on}))):null;
// something that's shut until it's tapped
function unfold(k,name,note,...what){const d=el("details","fold",el("summary",null,icon("right"),el("span",null,name,note?el("small",null,note):null)),...what);d.open=openF.has(k);d.ontoggle=()=>{d.open?openF.add(k):openF.delete(k)};return d}
function whoSheet(){if(!chat)return[];const agent=chat.agents.length>1?pick("Agent","agent",chat.agents,chat.agent,v=>set({agent:v})):null;
 return chat.models.length>1?[group(agent),head("Model"),choose("laptop",chat.models,chat.model,v=>set({model:v}))]:[group(agent)||el("p","small","There's nothing else to pick.")]}
const home=()=>path&&history.go(-path.length);
function models(l){return choose("laptop",l,chat.model,v=>set({model:v}),home)}
function whoPage(){if(!chat)return[];const ag=mineItem("chat_agent"),now=ag&&ag.options.find(o=>o.id===ag.value),f=own.folders.filter(f=>f.items.length),some=own.pinned.length||f.length;
 return[ag?group(valRow(el("span","l","Agent"),now?now.name:"Default",()=>enterSet("who/agent"),"agent")):null,...(some?[own.pinned.length?head("Pinned"):null,own.pinned.length?models(own.pinned):null,f.length?head("Folders"):null,group(...f.map(f=>{const on=f.items.find(m=>m.id===chat.model);return goRow(f.name,"folder",()=>enterSet("who/"+f.name),on?on.name:f.items.length+(f.items.length===1?" model":" models"))})),own.rest.length?head("Models"):null,own.rest.length?models(own.rest):null]:[head("Model"),models(chat.models)]),stageRow()]}
// the same as a menu under its button, on a computer
function whoMenu(){if(!chat)return[];if(!own||!own.chat)return whoSheet();const ag=mineItem("chat_agent"),now=ag&&own.agents.find(g=>g.id===ag.value),f=own.folders.filter(f=>f.items.length),edit=id=>{shut();editAgent(id)},l=l=>choose("laptop",l,chat.model,v=>set({model:v}));let a=null;
 if(ag){const s=dropdown(ag.options,ag.value);s.setAttribute("aria-label","Agent");s.onchange=()=>{s.blur();mine({do:"set",key:ag.key,value:s.value})};a=el("div","tight",el("span","l","Agent"),s,now?button("tb2","Edit "+now.name,"edit",()=>edit(now.id)):null,button("tb2","New agent","plus",()=>edit("new")))}
 const some=own.pinned.length||f.length;return[group(a),head("Model"),...(some?[own.pinned.length?l(own.pinned):null,...f.map(f=>unfold("models/"+f.name,f.name,(f.items.find(m=>m.id===chat.model)||{name:""}).name,l(f.items))),own.rest.length?l(own.rest):null]:[l(chat.models)]),stageRow(),group(goRow("Model settings","sliders",()=>{shut();enterSet("models")}))]}
// a tap takes the agent, the pencil opens it
async function editAgent(id){if(await mine({do:"agent-edit",id})){dirty=false;enterSet("editor")}}
function agentPage(){const ag=mineItem("chat_agent");if(!ag)return[];
 return[group(...ag.options.map(o=>{const on=o.id===ag.value,g=own.agents.find(g=>g.id===o.id),b=el("button","do"+(on?" on":""),el("span","l",o.name,g&&g.note?el("small",null,g.note):null),on?icon("check"):null);b.type="button";b.setAttribute("aria-pressed",on);b.onclick=async()=>{if(!on)await mine({do:"set",key:ag.key,value:o.id});home()};return el("div","two",b,g?button("tb2","Edit "+o.name,"edit",()=>editAgent(o.id)):null)})),
  group(goRow("New agent","plus",()=>editAgent("new"))),own.agents_note?el("p","small",own.agents_note):null]}
// thinking, and the model's own switches
function traySheet(){if(!chat)return[];if(chat.compose!=="chat")return pageOptions();const o=chat.thinking_options,cap=mineItem("thinking_cap"),perm=mineItem("perm"),dirs=perm?own.chat.sections[0].items.filter(i=>/^dir_drop:/.test(i.key)):[],sw=chat.switches.map(s=>toggle(s.label,"talk",s.help,s.on,on=>set({switch:s.key,on})));
 return[el("h2","big","Thinking"),o.length>1?few(o.map(x=>({id:x,name:x})),chat.thinking,v=>set({thinking:v})):el("p","small","This model has no levels to choose from."),cap?group(setting(cap)):null,sw.length?head(chat.model_name||"This model"):null,group(...sw),
  perm?el("h2",null,"Permissions",ask("Permissions","Read only: looks at files, but changes and runs nothing. Ask: asks before it runs code or changes a file. Auto: runs code in an offline container and changes files, and asks for the rest. Allow all: asks only for files that may hold passwords, until you leave this chat.")):null,perm?few(perm.options,perm.value,async v=>{if(v==="all"&&!await sure("The model can then run code, go online, and change or delete files without asking, until you leave this chat. Go on?","Allow all",true)){open(traySheet);return}mine({do:"set",key:"perm",value:v})}):null,
  group(...dirs.map(setting)),
  noRoom.length?head("Also"):null,group(...noRoom.map(x=>x.open?(()=>{const b=el("button","do",icon(x.ic),el("span",null,x.name),icon("right"));b.type="button";b.onclick=()=>open(x.open);return b})():toggle(x.name,x.ic,x.help,x.on,x.fn)))]}
// everything that sounds
function audioSheet(){if(!chat)return[];const vo=mineItem("chat_voice"),vm=mineItem("chat_voice_model");
 return[el("h2","big","Audio"),group(toggle("Speak replies here","speak","Each reply is read aloud on this device, starting while it's still being written.",chat.aloud||chat.talk,speakHere),chat.can_hear||chat.hears_itself?toggle("Conversation","mic","Hands-free: talk, wait for a moment, and it answers out loud. Then it listens again.",chat.talk,converse):null,!chat.theater&&!chat.talk?toggle("Voice pre-prompt","chat","Adds the voice's instructions to the system prompt, and the model can make clips when you ask.",chat.knows_voice,v=>set({knows_voice:v})):null),
  group(vo&&vo.options.length>1?setting(vo):chat.voices.length>1?pick("Voice","talk",chat.voices,chat.voice,v=>set({voice:v})):null,vm&&vm.options.length>1?setting(vm):null)]}
// on the Pictures and Speech pages: their own settings
let pg={avoid:"",seed:"",steps:"",cfg:"",count:"1"};
function pageOptions(){const pic=chat.compose==="picture",p=own&&own.pages.find(p=>p.id==="media"),s=p&&p.sections.find(s=>s.name===(pic?"Pictures":"Speech"));if(!s)return[el("p","small",own?"There's nothing to set here.":"One moment…")];
 const f=(k,name,hint,num)=>{const i=el("input",num?"num":"txt");if(num)i.inputMode="decimal";i.placeholder=hint;i.value=pg[k];i.setAttribute("aria-label",name);i.oninput=()=>{pg[k]=i.value};return el("label",null,el("span","l",name),i)};
 const vo=mineItem("chat_voice"),vm=mineItem("chat_voice_model");
 return pic?[head("How many"),few(["1","2","3","4"].map(x=>({id:x,name:x})),pg.count,v=>{pg.count=v;sheet()}),group(...s.items.slice(1).map(setting)),unfold("pg","More","Leave out, seed, steps",group(f("avoid","Leave out","e.g. text, people"),f("seed","Seed","random",1),f("steps","Steps","usual",1),f("cfg","Follow the prompt","usual",1)))]
  :[head("Voice"),group(vo?setting(vo):null,vm?setting(vm):null,...s.items.filter(i=>i.key==="voice_style").map(setting)),el("p","small","More voices: Settings › Voices.")]}
// two agents on stage: a bar above the box, and what each is like
function stageBar(){const b=$("stagebar"),s=own&&own.stage,on=!!(chat.theater&&isOwn);b.hidden=!on;if(!on)return;if(!s){mine({quiet:true});return}
 const run=el("button","tb",chat.streaming||s.running?"Stop":chat.rows.length?"Go on":"Start");run.type="button";run.onclick=()=>mine({do:"stage",key:"go"});const set=el("button","tb","Set up");set.type="button";set.onclick=()=>open(stageSheet);b.replaceChildren(icon("mask"),el("span",null,"Theater"),set,run)}
function stageSheet(){const s=own&&own.stage;if(!s)return[];const put=(key,value,who)=>mine({do:"stage",key,value,who});
 const long=(name,hint,value,fn)=>{const t=el("textarea");t.rows=3;t.value=value;t.placeholder=hint;t.setAttribute("aria-label",name);t.onchange=()=>fn(t.value);return el("div","longer",el("small",null,name),t)};
 if(s.open>=0&&s.cast){const c=s.cast,txt=(name,hint,value,key)=>{const i=el("input","txt");i.placeholder=hint;i.value=value;i.setAttribute("aria-label",name);i.onchange=()=>put(key,i.value);return el("label",null,el("span","l",name),i)},sel=(name,items,value,key)=>{const d=dropdown(items,value);d.onchange=()=>{d.blur();put(key,d.value)};return el("div",null,el("span","l",name),d)};
  const back=el("button","wide main","Done");back.type="button";back.onclick=()=>put("open",null,-1);
  return[el("h2","big","Character "+(s.open+1)),group(txt("Name",c.hint,c.name,"name"),long("Part","Who they are, what they want, how they talk",c.part,v=>put("part",v)),sel("Model",c.models,c.model,"model"),sel("Thinking",c.levels,c.level,"level"),sel("Voice",c.voices,c.voice,"voice"),c.voice_models.length>1?sel("Voice model",c.voice_models,c.voice_model,"voice_model"):null,txt("Delivery","e.g. tired, slower",c.style,"style")),back]}
 const actor=k=>{const d=dropdown(s.agents,s.actors[k]);d.onchange=()=>{d.blur();put("actor",d.value,k)};const m=el("button","tb","Edit");m.type="button";m.onclick=()=>put("open",null,k);return el("div",null,el("span","l",k?"Second":"First"),d,m)};
 return[el("h2","big","Theater"),group(actor(0),actor(1),s.running?null:long("The scene","Where they are, what they want, how it starts",s.scene,v=>put("scene",v))),el("p","small",s.status)]}
// a question: true for yes. (Not the browser's own box: a phone may refuse to show those, and then the answer is no)
function sure(text,yes,bad){return new Promise(done=>{const was=sheet,cls=$("sheet").className,css=$("sheet").style.cssText,keep=was?[...$("sheetbody").childNodes]:null,end=v=>{onshut=null;shut();if(was&&!v){sheet=was;$("sheet").className=cls;$("sheet").style.cssText=css;$("shade").classList.toggle("clear",/pop/.test(cls));$("sheetbody").replaceChildren(...keep);$("shade").hidden=$("sheet").hidden=false}done(v)},
 b=(t,c,v)=>{const x=el("button","wide "+c,t);x.type="button";x.onclick=()=>end(v);return x};shut();$("sheet").classList.remove("card");anchor(false);sheet=()=>{};onshut=()=>done(false);$("sheetbody").replaceChildren(el("p","ask",text),b(yes||"Yes",bad===false?"main":"main danger",true),b("Cancel","plain2",false));$("shade").hidden=$("sheet").hidden=false})}
// a sheet with something to fill in (it isn't drawn again while it's open)
function form(title,fields,ok,fn,extra){const get={},k=[el("h2","big",title)];for(const f of fields){const e=f.options?dropdown(f.options,f.value):el("input");if(!f.options){e.type=f.secret?"password":"text";e.value=f.value||"";e.maxLength=200;e.autocomplete="off"}get[f.key]=()=>e.value;k.push(el("label","field",el("span",null,f.name),e))}
 const err=el("p","err"),b=el("button","wide main",ok);b.type="button";b.onclick=async()=>{b.disabled=true;const v={};for(const x in get)v[x]=get[x]();const bad=await fn(v);b.disabled=false;if(bad)err.textContent=bad;else shut()};k.push(err,b,...(extra||[]));
 sheet=()=>{};$("sheet").classList.add("card");anchor(false);$("sheetbody").replaceChildren(...k);$("shade").hidden=$("sheet").hidden=false;$("sheet").scrollTop=0;const i=$("sheetbody").querySelector("input");if(i&&!touch)i.focus()}
function dropdown(items,value){const s=el("select");for(const o of items){const e=el("option",null,o.name);e.value=o.id;s.append(e)}s.value=value;return s}
// the ring: how full the chat is
function usageSheet(){if(!chat)return[];const line=(n,v)=>v?el("div","use",el("span",null,n),el("b",null,v)):null,full=chat.level||0,bar=el("div","meter"+(full>=.8?" hot":full>=.6?" warm":""),el("i"));bar.firstChild.style.width=Math.max(2.5,Math.min(1,full)*100)+"%";
 const about="What the model can keep in mind for this chat."+(chat.context_how?" "+chat.context_how+".":"")+" Compact frees up room: the model gets a short summary, and you can still read every message.";
 return[el("h2","big","Context",ask("Context",about)),chat.context_max?bar:null,line("Used",chat.context_used+(chat.context_max?" ("+chat.context_text+")":" tokens")),line("Free",chat.context_left),line("Total",chat.context_max?chat.context_max+" tokens":""),
  chat.compose==="chat"&&!chat.guest?(()=>{const b=el("button","wide soft","Compact");b.type="button";b.disabled=chat.can_compact===false||chat.streaming||chat.compacting;b.onclick=()=>{shut();post("api/compact")};return b})():null]}

// ---- the drawer at the left: pages, chats, settings. It follows the finger ------------------------------------------
let own=null,isOwn=false,sideOn=false,into="";const SEG={Chat:"chat",Pictures:"pic",Speech:"speak"};
// what only your own devices get: the saved chats, the settings, the agents. One at a time, in order
let line=Promise.resolve(true),wrong="",asked="",folder=null;
// (just the chats and where this device is: quick)
const look2=()=>own?mine({lite:true,quiet:true}):mine({quiet:true});
const mine=ask=>line=line.then(()=>mineNow(ask)).catch(()=>false);
async function mineNow(ask){const quiet=ask&&ask.quiet;if(quiet)delete ask.quiet;const r=await post("api/own",ask||{}),v=await r.json().catch(()=>null);if(v&&v.pages)own=v;else if(v&&v.chats&&own)Object.assign(own,v);wrong=(v&&v.error)||(r.ok?"":r.status===403||r.status===404?"This device isn't signed in as you.":"The PC didn't answer.");asked=(v&&v.ask)||"";folder=(v&&v.folder)||null;
 if(path){$("seterr").hidden=!wrong;$("seterr").textContent=wrong;drawSet(true)}else if(wrong&&!quiet)note(wrong);if(sideOn)side();if(sheet)sheet();if(chat)render();return!wrong}
const tell=async ask=>(await mine({...ask,quiet:true}))?"":wrong;
// a chat's or folder's own menu
let fset=null;
async function folderSettings(c){if(!await mine({do:"folder-info",id:c.id}))return;if(!folder)return;fset={...folder,id:c.id,title:c.title};enterSet("folder")}
function folderPage(){const f=fset,c=own.chats.find(c=>c.id===f.id),lock=c?c.lock:f.lock,go=(label,ic,fn,bad)=>{const b=el("button","do"+(bad?" bad":""),icon(ic),el("span",null,label));b.type="button";b.onclick=fn;return b};
 const n=el("input","txt");n.value=f.name;n.maxLength=200;n.setAttribute("aria-label","Name");n.oninput=()=>f.name=n.value;const a=dropdown(f.agents,f.agent);a.setAttribute("aria-label","New chats in it use");a.onchange=()=>{f.agent=a.value;a.blur()};
 const s=el("button","wide main","Save");s.type="button";s.onclick=async()=>{s.disabled=true;n.blur();if(await tell({do:"folder-save",id:f.id,name:f.name,agent:f.agent}))s.disabled=false;else history.back()};
 return[group(el("label",null,el("span","l","Name"),n),el("div",null,el("span","l","New chats in it use"),a)),s,head("Its agents"),group(go("New agent for it","agent",async()=>{if(await mine({do:"agent-edit",id:"new",folder:f.id})){dirty=false;enterSet("editor")}})),
  head("Password"),group(go(lock==="open"?"Change it…":"Set a password…","lock",()=>form("A password for this folder",[{key:"password",name:"Password",secret:true},{key:"again",name:"Again",secret:true}],"Save",v=>v.password?tell({do:"folder-save",id:f.id,name:f.title,password:v.password,again:v.again}):"Type a password.")),
   lock==="open"?go("Remove it","lock",async()=>await sure("Remove the password of “"+f.title+"”? What's in it is no longer locked.","Remove")&&mine({do:"folder-open",id:f.id}),true):null)]}
function rowMenu(c){const f=c.folder,folders=own.chats.filter(x=>x.folder),items=[];
 const rename=()=>form("Rename the chat",[{key:"name",name:"Title",value:c.title}],"Save",v=>tell({do:"chat-rename",id:c.id,name:v.name}));
 const A=(label,ic,fn,bad)=>{const b=el("button","do"+(bad?" bad":""),icon(ic),el("span",null,label));b.type="button";b.onclick=()=>{shut();fn()};items.push(b)};
 if(f&&c.lock==="locked")A("Unlock…","lock",()=>unlockFolder(c));
 else{if(f){A("New chat in it","plus",()=>{slide(false);opening();mine({do:"chat-in",id:c.id}).then(look2)});A("Settings…","sliders",()=>folderSettings(c));}else A("Rename…","edit",rename);
  if(!f&&folders.length)A("Move…","folder",()=>form("Move to",[{key:"to",name:"Folder",value:c.in||"",options:[{id:"",name:"No folder"},...folders.map(x=>({id:x.id,name:x.title+(x.lock==="locked"?" (locked)":"")}))]}],"Move",v=>tell({do:"chat-move",id:c.id,to:v.to})));
  if(f&&c.lock==="open"){A("Lock it now","lock",()=>{into="";mine({do:"folder-lock",id:c.id})});}}
 A("Delete…","trash",async()=>{if(!f){if(await sure("Delete “"+(c.title||"New chat")+"” for good?","Delete"))mine({do:"chat-delete",id:c.id});return}if(await mine({do:"folder-ask",id:c.id})&&asked&&await sure(asked,"Delete"))mine({do:"folder-delete",id:c.id})},true);
 open(()=>[el("h2","big",c.title||"New chat"),group(...items)])}
const unlockFolder=(c,then)=>form("Unlock “"+c.title+"”",[{key:"password",name:"Password",secret:true}],"Unlock",async v=>{const bad=await tell({do:"folder-unlock",id:c.id,password:v.password});if(!bad&&then)then();return bad});
// another chat is on its way: the page says so at once
// (what still comes of the chat before it isn't drawn; if nothing else comes, that chat is back)
let going=null;
function opening(){stick=true;const e=el("div","empty",el("i","spin big"));shown=[{k:"opening",e}];$("rows").replaceChildren(e);$("status").textContent="";const g=going={id:chat.chat_id,till:performance.now()+1500};setTimeout(()=>{if(going===g){going=null;if(chat)render()}},1550)}
let sideKey="",dirs=new Set(),lastDir="",folded=false;try{folded=localStorage.getItem("side")==="0"}catch(e){}
// (the window was made wider or narrower, or the tablet turned)
const relay=()=>{if(desk()!==document.body.classList.contains("desk"))layout()};
function foldSide(v){folded=v;try{localStorage.setItem("side",v?"0":"1")}catch(e){}layout()}
function layout(){const d=desk(),b=document.body;b.classList.toggle("desk",d);b.classList.toggle("folded",d&&folded);sideKey="";if(d){b.classList.remove("sided");sideOn=!folded;$("side").inert=folded;$("side").style.transform="";$("scrim").style.opacity="";if(sideOn)side()}else{sideOn=true;slide(false)}if(sheet)shut();if(path)drawSet(true)}
function side(){if(!chat)return;const D=desk();if(D&&chat.folder_id&&lastDir!==chat.chat_id)dirs.add(chat.folder_id);lastDir=chat.chat_id;
 // (drawn anew only when something in it changed, or a click would miss what was just replaced)
 const key=JSON.stringify([D,into,[...dirs],isOwn,asks.invite,chat.mode,chat.guest,chat.compose,chat.compose_options,!!chat.rows.length,chat.apps,own&&[own.list,own.private,own.pages.length,own.chats]]);if(key===sideKey&&$("sidefoot").firstChild)return;sideKey=key;
 const temp=chat.mode==="Temporary",go=(label,ic,fn,bad)=>{const b=el("button","do"+(bad?" bad":""),icon(ic),el("span",null,label));b.type="button";b.onclick=fn;return b};
 $("sidetop").replaceChildren(...[chat.compose_options&&chat.compose_options.length>1&&!chat.guest?few(chat.compose_options.map(o=>({id:o.toLowerCase().replace(/s$/,""),name:o})),chat.compose,k=>{set({compose:k}).then(()=>isOwn&&look2())},SEG):null,
  chat.guest?(chat.rows.length?go("Start over","trash",()=>{slide(false);editing=null;note("");post("api/new")},true):null):go(temp?"Clear this chat":chat.compose==="picture"?"New set of pictures":chat.compose==="speech"?"New set of clips":"New chat",temp?"trash":"plus",()=>{slide(false);if(!isOwn||temp||!own||!own.list)return fresh();opening();editing=null;note("");mine({do:"chat-in",id:into}).then(look2)},temp),
  isOwn&&!chat.guest&&own&&own.pages.length?(own.private||temp?go("Back to saved chats","chat",async()=>{if(chat.rows.length&&!await sure("Leave the private chat? It's wiped.","Leave"))return;slide(false);await mine({do:"private",on:false});mine({quiet:true})}):go("Private chat","lock",async()=>{slide(false);await mine({do:"private",on:true});mine({quiet:true})})):null].filter(Boolean));
 if(D)into="";const l=$("sidelist"),y=l.scrollTop,at=isOwn&&own&&own.list&&into?own.chats.find(c=>c.folder&&c.id===into&&c.lock!=="locked"):null;if(!at)into="";let rows=[];
 if(isOwn&&own&&own.list){const enter=c=>{if(D){dirs.has(c.id)?dirs.delete(c.id):dirs.add(c.id);return side()}into=c.id;l.scrollTop=0;side()};
  const list=own.chats.filter(c=>at?!c.folder&&c.in===at.id:c.folder||!c.in),into2=c=>{slide(false);opening();mine({do:"chat-in",id:c.id}).then(look2)};
  rows=(D?list.flatMap(c=>c.folder&&c.lock!=="locked"&&dirs.has(c.id)?[c,...own.chats.filter(x=>!x.folder&&x.in===c.id)]:[c]):list).map(c=>{const b=el("button","ch"+(c.current?" on":"")+(D&&c.in&&!c.folder?" in":"")+(c.folder&&dirs.has(c.id)?" open":""),c.folder?icon(c.lock==="locked"?"lock":"folder"):null,el("span",null,el("b",null,c.title||"New chat"),el("small",null,c.when)),c.working?el("i","spin"):c.folder&&c.lock!=="locked"?icon("right"):null);b.type="button";if(D)b.title=[c.title||"New chat",c.when].join("\n");
   b.onclick=()=>{if(c.folder)return c.lock==="locked"?unlockFolder(c,()=>enter(c)):enter(c);slide(false);if(c.current)return;opening();mine({do:"open",id:c.id}).then(look2)};
   const m=button("dots3","Options for “"+(c.title||"New chat")+"”","more",()=>rowMenu(c));return el("div","chr",b,D&&c.folder&&c.lock!=="locked"?button("dots3","New chat in “"+c.title+"”","plus",()=>into2(c)):null,m)});
  if(at){const back=el("button","fback",icon("back"),el("b",null,at.title));back.type="button";back.setAttribute("aria-label","Out of the folder "+at.title);back.onclick=()=>{into="";l.scrollTop=0;side()};rows.unshift(el("div","chh in",back,button("dots3","Options for the folder","more",()=>rowMenu(at))));if(rows.length<2)rows.push(el("p","small","Nothing in this folder yet."))}
  else{rows.unshift(el("div","chh",el("span",null,chat.compose==="picture"?"Pictures":chat.compose==="speech"?"Speech":"Chats"),button("dots3","New folder","folder",()=>form("New folder",[{key:"name",name:"Name"}],"Make it",v=>tell({do:"folder-save",id:"",name:v.name})))));if(rows.length<2)rows.push(el("p","small","Nothing saved here yet."))}}
 else if(isOwn&&own&&!temp)rows=[el("p","small","The list of saved chats is off. Turn it on on the PC: Settings › Remote access.")];
 l.replaceChildren(...rows);l.scrollTop=y;
 $("sidefoot").replaceChildren(...[...(chat.apps||[]).filter(x=>safeUrl(x.url)).map(x=>{const a=el("a","do",icon("out"),el("span",null,x.name));a.href=safeUrl(x.url);a.target="_blank";a.rel="noopener noreferrer";return a}),
  isOwn?go("Settings","sliders",()=>{slide(false);enterSet("")}):chat.guest?asks.invite?null:go("Sign in as yourself","lock",()=>{slide(false);signIn()}):el("p","small","This device gets a private chat only. To sign in as yourself, turn on a pairing code on the PC.")].filter(Boolean))}
function slide(on){if(desk())return;const was=sideOn;sideOn=on;const s=$("side");s.style.transition=s.style.transform="";$("scrim").style.opacity="";document.body.classList.toggle("sided",on);s.inert=!on;if(on&&!was){$("input").blur();into=chat&&chat.folder_id||"";side();if(isOwn)look2()}}
$("scrim").onclick=()=>slide(false);
{let t=null;const w=()=>$("side").offsetWidth;
 // (not where something else moves sideways, or is being read closely)
 const taken=e=>{for(let n=e;n&&n!==document.body;n=n.parentElement){if(n.id==="view"||n.id==="sheet"||n.id==="pair"||n.tagName==="TEXTAREA"||n.tagName==="INPUT"||n.tagName==="SELECT")return true;if(n.scrollWidth>n.clientWidth+4&&/auto|scroll/.test(getComputedStyle(n).overflowX))return true}return false};
 addEventListener("touchstart",e=>{t=e.touches.length===1&&chat&&!desk()&&(!$("menu").hidden||path)&&!sheet&&!view&&!taken(e.target)&&!String(getSelection())?{x:e.touches[0].clientX,y:e.touches[0].clientY,at:e.timeStamp,go:false,set:!!path}:null},{passive:true});
 addEventListener("touchmove",e=>{if(!t)return;const dx=e.touches[0].clientX-t.x,dy=e.touches[0].clientY-t.y;
  if(!t.go){if(Math.abs(dy)>12&&Math.abs(dy)>Math.abs(dx)){t=null;return}if(Math.abs(dx)<12||Math.abs(dx)<1.4*Math.abs(dy))return;if(t.set?dx<0:sideOn?dx>0:dx<0){t=null;return}t.go=true;t.x+=dx>0?12:-12;if(!t.set&&!sideOn){$("input").blur();side()}}
  if(e.cancelable)e.preventDefault();t.dx=e.touches[0].clientX-t.x;if(t.set)return;
  const p=Math.max(0,Math.min(1,(sideOn?1:0)+t.dx/w()));t.p=p;$("side").style.transition="none";$("side").style.transform="translateX("+(p-1)*100+"%)";$("scrim").style.opacity=p},{passive:false});
 const end=e=>{if(t&&t.go){const quick=Math.abs(t.dx)>30&&e.timeStamp-t.at<300;if(t.set){if(t.dx>70||quick)history.back()}else slide(quick?t.dx>0:t.p>.5)}t=null};
 addEventListener("touchend",end);addEventListener("touchcancel",end)}

// ---- settings: a page for each part, for your own devices ------------------------------------------------------------
let path=null,openF=new Set(),dirty=false,stale=false;
function enterSet(p){path=path||[];path.push(p);history.pushState({set:path.length},"");$("seterr").hidden=true;untip();drawSet();if(path.length>1&&!desk())come(1);if(p===""||p==="who")mine({quiet:true})}
const still=matchMedia("(prefers-reduced-motion:reduce)");
function come(way){const b=$("setbody");if(b.animate)b.animate([{opacity:0,...(still.matches?{}:{transform:"translateX("+way*32+"px)"})},{opacity:1,transform:"none"}],{duration:way>0?240:180,easing:"cubic-bezier(.23,1,.32,1)"})}
function leave(){path=null;$("set").hidden=true;untip()}
// on a computer: another page from the list beside it (first out of what's open on top)
let next=null;
function turn(id){if(path.length>1){next=id;history.go(1-path.length);return}if(path[0]===id)return;outOf(path[0]);path[0]=id;$("seterr").hidden=true;drawSet()}
const outside=()=>path&&history.go(-path.length);
function setNav(now){const b=(id,name,ic)=>{const x=el("button","do"+(id===now?" on":""),icon(ic),el("span",null,name));x.type="button";if(id===now)x.setAttribute("aria-current","page");x.onclick=()=>turn(id);return x},pg=id=>{const g=own.pages.find(g=>g.id===id);return g?b(id,g.name,g.icon):null},known=["before","models","media","tools","extensions","remote","display"];
 $("setnav").replaceChildren(...(own?[el("h2",null,"Settings"),pg("models"),b("agents","Agents","agent"),pg("media"),own.voices.models.length||own.voices.list.length?b("voices","Voices","talk"):null,pg("tools"),pg("extensions"),...own.pages.filter(g=>!known.includes(g.id)).map(g=>b(g.id,g.name,g.icon)),pg("remote"),own.security&&own.security.saved?b("security","Security","lock"):null,pg("display"),el("div","gap"),toggle("Advanced","sliders","Shows settings few people need.",own.advanced,v=>mine({do:"set",key:"advanced",value:v}))]:[]).filter(Boolean))}
// one setting, as the PC describes it
const itemOf=k=>own&&[...own.pages,own.chat,own.editor].filter(Boolean).flatMap(p=>p.sections).flatMap(s=>s.items).find(i=>i.key===k);
async function put(x,v){if(x.sure&&!await sure(x.sure,"Go on",false)){drawSet(true);if(sheet)sheet();return}if(x.key.startsWith("ed"))dirty=true;await mine({do:"set",key:x.key,value:v})}
function valRow(name,value,fn,ic){const d=el("div","do val",ic?icon(ic):null,name,el("span","v",value),icon("right"));d.tabIndex=0;d.setAttribute("role","button");d.onclick=fn;d.onkeydown=e=>{if(e.key==="Enter"&&e.target===d)fn()};return d}
function pickPage(k){const x=itemOf(k);if(!x||!x.options)return[];const b=el("p","sub",x.note||"");return[x.note?b:null,group(...x.options.map(o=>{const on=o.id===x.value,r=el("button","do"+(on?" on":""),el("span","l",o.name),on?icon("check"):null);r.type="button";r.setAttribute("aria-pressed",on);r.onclick=async()=>{if(!on)await put(x,o.id);history.back()};return r})),k==="chat_voice"?group(goRow("Make or add voices","plus",()=>enterSet("voices"))):null]}
function setting(x){
 const name=el("span","l",el("span",null,x.name,x.help?ask(x.name,x.help):null),x.note?el("small",null,x.note):null);
 if(x.kind==="switch"){const i=el("input","tog");i.type="checkbox";i.checked=x.value;i.setAttribute("aria-label",x.name);i.onchange=()=>put(x,i.checked);return el("label",null,name,i)}
 if(x.kind==="choice"&&x.options.length>5&&!desk()){const o=x.options.find(o=>o.id===x.value);return valRow(name,o?o.name:"",()=>{if(sheet)shut();enterSet("pick:"+x.key)})}
 if(x.kind==="choice"){const s=dropdown(x.options,x.value);s.setAttribute("aria-label",x.name);s.onchange=()=>{s.blur();put(x,s.value)};return el("div",null,name,s)}
 if(x.kind==="button"){const b=el("button","do go"+(/^(Delete|Remove)/.test(x.name)?" bad":""),el("span",null,x.name));b.type="button";b.onclick=async()=>{if(!x.sure||await sure(x.sure,"Go on"))await mine({do:"press",key:x.key})};return b}
 if(x.kind==="copy"){const b=el("button","do go",el("span",null,x.name));b.type="button";b.onclick=()=>copy(x.value,{replaceChildren:i=>b.replaceChildren(el("span",null,i.innerHTML===icon("check").innerHTML?"Copied":x.name))});return b}
 if(x.kind==="says")return el("div","says",x.name);
 if(x.kind==="long"){const t=el("textarea");t.rows=7;t.value=x.value;t.placeholder=x.hint;t.setAttribute("aria-label",x.name);t.onchange=()=>put(x,t.value);return el("div","longer",el("small",null,x.name),t)}
 const i=el("input",x.kind==="number"?"num":"txt");if(x.kind==="number")i.inputMode="decimal";if(x.kind==="secret"){i.type="password";i.autocomplete="off"}i.maxLength=300;i.placeholder=x.hint;i.value=x.value;i.setAttribute("aria-label",x.name);i.onchange=()=>put(x,i.value);i.onkeydown=e=>{if(e.key==="Enter")i.blur()};return el("label",null,name,i)}
const goRow=(label,ic,fn,small)=>{const e=el("button","do",ic?icon(ic):null,el("span","l",label,small?el("small",null,small):null),icon("right"));e.type="button";e.onclick=fn;return e};
// a page's first settings, and a line for each of its topics that opens a page of its own
function sections(p,at){const all=p.sections.filter(s=>s.name!=="Your voices").map(s=>({...s,items:s.items.filter(i=>!i.adv||own.advanced)})).filter(s=>s.items.length),named=all.filter(s=>s.name),one=all.length===1;
 if(at){const s=all.find(s=>s.name===at);return s?[s.note?el("p","sub",s.note):null,...topic(s)]:[]}
 if(one)return topic(all[0]);if(desk())return[...all.filter(s=>!s.name).flatMap(topic),...named.map(s=>unfold(p.id+"/"+s.name,s.name,s.note||state(s),...topic(s)))];return[...all.filter(s=>!s.name).flatMap(topic),group(...named.map(s=>goRow(s.name,null,()=>enterSet(p.id+"/"+s.name),s.note||state(s))))]}
// what a topic is set to, when that says it: its first switch
const state=s=>{const f=s.items[0];return f&&f.kind==="switch"&&f.name===s.name?f.value?"On":"Off":""};
function topic(s){const pins=s.items.filter(i=>i.key.startsWith("pin:"));if(!pins.length)return[group(...s.items.map(setting))];
 // (a model is one line: its pin, its name, its folder)
 const rest=s.items.filter(i=>!/^(pin|place):/.test(i.key));return[group(...pins.map(x=>{const id=x.key.slice(4),f=s.items.find(i=>i.key==="place:"+id),b=button("tb2"+(x.value?" lit2":""),(x.value?"Unpin ":"Pin ")+x.name,"pin",()=>mine({do:"set",key:x.key,value:!x.value}));let d=null;if(f){d=dropdown(f.options,f.value);d.setAttribute("aria-label","Folder of "+x.name);d.onchange=()=>{d.blur();mine({do:"set",key:f.key,value:d.value})}}return el("div","pinrow",b,el("span","l",x.name),d)})),head("Folders"),group(...rest.map(setting))]}
function drawSet(same){if(!path)return;const D=desk();if(D&&path[0]==="")path[0]="models";const p=path[path.length-1],b=$("setbody"),at=document.activeElement,y=b.scrollTop;
 // (not while something is being typed: when that's done)
 if(same&&at&&b.contains(at)&&(at.tagName==="TEXTAREA"||at.matches(".num,.txt,.txt2"))){stale=true;return}
 stale=false;$("set").hidden=false;if(D){const o=p.split("/")[0];setNav(o==="editor"||o==="before"?"agents":o)}$("setback").hidden=D&&path.length<2;let name="Settings",k=[];
 const row=goRow,pg2=id=>{const g=own.pages.find(g=>g.id===id);return g?row(g.name,g.icon,()=>enterSet(id)):null};
 if(!own)k=[el("p","small",wrong||"One moment…")];
 else if(p===""){const known=["before","models","media","tools","extensions","remote","display"],more=own.pages.filter(g=>!known.includes(g.id)).map(g=>row(g.name,g.icon,()=>enterSet(g.id)));
  k=[head("Chat"),group(pg2("models"),row("Agents","agent",()=>enterSet("agents"))),head("Pictures and sound"),group(pg2("media"),own.voices.models.length||own.voices.list.length?row("Voices","talk",()=>enterSet("voices")):null),head("What models can do"),group(pg2("tools"),pg2("extensions"),...more),head("This PC"),group(pg2("remote"),own.security&&own.security.saved?row("Security","lock",()=>enterSet("security")):null,pg2("display")),group(toggle("Advanced","sliders","Shows settings few people need.",own.advanced,v=>mine({do:"set",key:"advanced",value:v})))]}
 else if(p==="who"){name="Model and agent";k=whoPage()}
 else if(p==="who/agent"){name="Agent";k=agentPage()}
 else if(p.startsWith("who/")){name=p.slice(4);const f=own.folders.find(f=>f.name===name);k=[f?models(f.items):null]}
 else if(p.startsWith("pick:")){const x=itemOf(p.slice(5));name=x?x.name:"";k=pickPage(p.slice(5))}
 else if(p==="folder"){name="Folder settings";k=fset?folderPage():[]}
 else if(p==="agents"){name="Agents";const go=async id=>{if(await mine({do:"agent-edit",id})){dirty=false;enterSet("editor")}};k=[group(...own.agents.map(g=>row(g.name,"agent",()=>go(g.id),g.note)),row("New agent","plus",()=>go("new"))),D?unfold("before","Before every system prompt","Your own text, for every chat and agent",...sections(own.pages.find(g=>g.id==="before")||{sections:[]})):group(goRow("Before every system prompt",null,()=>enterSet("before"),"Your own text, for every chat and agent")),own.agents_note?el("p","small",own.agents_note):null]}
 else if(p==="editor"){const e=own.editor;if(e){name=e.name||"Agent";
  const save=el("button","wide main","Save");save.type="button";save.onclick=async()=>{save.disabled=true;if(document.activeElement)document.activeElement.blur();if(await mine({do:"agent-save"})){dirty=false;history.back()}else{save.disabled=false;$("setbody").scrollTop=0}};
  const gone=el("button","wide plain bad","Delete");gone.type="button";gone.onclick=async()=>{if(await sure("Delete “"+e.name+"”? It can't be brought back.","Delete")&&await mine({do:"agent-delete"})){dirty=false;history.back()}};k=[...sections(e),save,e.gone?gone:null]}}
 else if(p==="voices"){name="Voices";k=voicesPage()}
 else if(p==="security"){name="Security";k=securityPage()}
 else{const cut=p.indexOf("/"),id=cut<0?p:p.slice(0,cut),at=cut<0?"":p.slice(cut+1),g=id==="editor"?own.editor:own.pages.find(g=>g.id===id);if(g){name=at||g.name;k=sections(g,at)}}
 $("set").querySelector("h1").textContent=name;b.replaceChildren(...k.filter(Boolean));b.scrollTop=same?y:0}
let vm={about:"",model:"",sample:"",name:""};
function voicesPage(){const v=own.voices,k=[],txt=(key,name,hint)=>{const t=el("textarea","txt2");t.rows=2;t.value=vm[key];t.placeholder=hint;t.oninput=()=>{vm[key]=t.value};return el("div","longer",el("small",null,name),t)};
 const listen=id=>{const b=button("tb2",v.playing===id?"Stop":"Listen",v.playing===id?"stop":"play",()=>{unlock();mine({do:"voice-play",id})});return b};
 if(!v.models.length)return[el("p","small","QwkTray has no voice model set up.")];
 const md=dropdown(v.models,vm.model||v.model);md.onchange=()=>{vm.model=md.value;md.blur()};const mk=el("button","wide main",v.busy?"Making them…":"Make some to choose from");mk.type="button";mk.disabled=v.busy;mk.onclick=async()=>{unlock();if(await mine({do:"voice-make",about:vm.about,model:vm.model||v.model,sample:vm.sample}))watchVoices()};
 k.push(head("Make a voice"),group(txt("about","What it's like","e.g. warm older woman, slight rasp"),el("div",null,el("span","l","Voice model"),md),txt("sample","What it says to try it",v.sample)),mk);
 if(v.error)k.push(el("p","err",v.error));if(v.status)k.push(el("p","small",v.status));
 if(v.takes.length)k.push(head("Pick one"),group(...v.takes.map((t,n)=>{const keep=el("button","tb","Keep");keep.type="button";keep.onclick=()=>form("Keep this voice",[{key:"name",name:"Name",value:vm.name},...(v.places.length>1?[{key:"place",name:"Kept in",value:v.places[0].id,options:v.places}]:[])],"Keep",x=>tell({do:"voice-keep",n,name:x.name,place:x.place||""}));return el("div",null,el("span","l",t.label),listen(t.id),keep)})));
 if(v.list.length)k.push(head("Your voices"),group(...v.list.map(x=>{const more=button("tb2","Options for "+x.name,"more",()=>open(()=>[el("h2","big",x.name),group((()=>{const b=el("button","do",icon("edit"),el("span",null,"Rename…"));b.type="button";b.onclick=()=>{shut();form("Rename the voice",[{key:"name",name:"Name",value:x.name}],"Save",y=>tell({do:"set",key:"voice_name:"+x.id,value:y.name}))};return b})(),(()=>{const b=el("button","do bad",icon("trash"),el("span",null,"Delete…"));b.type="button";b.onclick=async()=>{shut();if(await sure("Delete the voice “"+x.name+"” for good?","Delete"))mine({do:"press",key:"voice_gone:"+x.id})};return b})())]));return el("div",null,el("span","l",x.name,el("small",null,[x.length,x.about].filter(Boolean).join(" · "))),listen(x.id),more)})));return k}
// (they're made one by one: look again until they're there)
async function watchVoices(){while(path&&path[path.length-1]==="voices"){await new Promise(f=>setTimeout(f,1500));if(!await mine({quiet:true})||!own||!own.voices.busy)break}}
function securityPage(){const s=own.security,k=[el("p","small",s.text)],go=(label,fn,bad)=>{const b=el("button","do go"+(bad?" bad":""),el("span",null,label));b.type="button";b.onclick=fn;return b},two=[{key:"password",name:"Password",secret:true},{key:"again",name:"Again",secret:true}];
 const all="Every saved chat is written anew on the PC, and every device signs in to its chats again.";
 k.push(group(s.can_spare?go(s.spare?"Change the password that opens them too…":"Add a password that opens them too…",()=>form("A password besides the Windows login",two,"Save",v=>tell({do:"spare",password:v.password,again:v.again}))):null,s.can_spare&&s.spare?go("Remove that password",async()=>await sure("Then only the Windows login opens your chats. Remove it?","Remove")&&mine({do:"spare",password:"",again:""}),true):null));
 k.push(head("How they're protected"),group(go("With the Windows login",async()=>await sure("Encrypt your saved chats with this PC's Windows login? "+all,"Go on",false)&&mine({do:"protect",kind:"windows"})),go("With a password…",()=>form("A password for all saved chats",[...two],"Go on",v=>tell({do:"protect",kind:"passphrase",password:v.password,again:v.again}),[el("p","small","Without it nobody can read them, you included. "+all)])),s.encrypted?go("Not at all",async()=>await sure("Keep your saved chats as plain files that any program on the PC can read? "+all,"Go on")&&mine({do:"protect",kind:"none"}),true):null));return k}
$("setbody").addEventListener("focusout",()=>setTimeout(()=>stale&&drawSet(true),50));
$("setback").onclick=()=>history.back();
// back out of the editor: what was changed is kept only on a yes
async function outOf(p){if(p!=="editor"||!own||!own.editor)return;if(dirty&&await sure("Save the changes to this agent?","Save",false)&&await mine({do:"agent-save"})){dirty=false;return}dirty=false;const bad=wrong;await mine({do:"agent-cancel"});if(bad)note("It wasn't saved: "+bad)}

async function fresh(){if(!chat)return;if(chat.mode==="Temporary"&&chat.rows.length&&!await sure("Wipe this chat? It can't be brought back.","Wipe it"))return;editing=null;note("");post("api/new")}

{const s=$("sheet"),sh=$("shade");let y=null,t0=0;s.addEventListener("touchstart",e=>{y=!s.classList.contains("card")&&s.scrollTop<=0&&e.touches.length===1&&e.target.tagName!=="SELECT"?e.touches[0].clientY:null;t0=e.timeStamp},{passive:true});
 // (it follows the finger, the dark behind it too; a flick is enough to close it)
 s.addEventListener("touchmove",e=>{if(y===null)return;const d=e.touches[0].clientY-y;if(d<=0){if(!s.style.transform)y=null;return}if(e.cancelable)e.preventDefault();s.style.transition=sh.style.transition="none";s.style.transform="translateY("+d+"px)";sh.style.opacity=1-Math.min(1,d/s.offsetHeight)},{passive:false});
 const end=e=>{if(y===null)return;const d=e.changedTouches[0].clientY-y,quick=d>24&&d/(e.timeStamp-t0)>.5;y=null;void s.offsetHeight;s.style.transition=sh.style.transition=s.style.transform=sh.style.opacity="";if(d>s.offsetHeight*.4||quick)shut()};s.addEventListener("touchend",end);s.addEventListener("touchcancel",end)}

// ---- a picture, large --------------------------------------------------------------------------------------------
function look(id,alt,row,k){view={s:1,x:0,y:0,p:new Map()};const acts=$("viewacts"),r=row===undefined?null:chat.rows[row],b=(t,fn)=>{const x=el("button","btn",t);x.type="button";x.onclick=()=>{history.back();setTimeout(fn,60)};return x};acts.replaceChildren(...(r&&r.role==="assistant"&&!chat.guest?[chat.can_change?b("Change",()=>{post("api/change",{n:row,k});if(chat.compose==="chat"&&!$("input").value.trim())$("input").value="/image ";$("input").focus();grow()}):null,isOwn&&chat.compose==="picture"?b("Again",()=>mine({do:"made-again",n:row})):null,isOwn&&chat.compose==="picture"?b("Delete",async()=>{if(await sure("Delete this picture for good?","Delete"))mine({do:"made-delete",n:row,k})}):null]:[]).filter(Boolean));$("viewtext").textContent=alt&&!/^(Your picture|Picture made here)$/.test(alt)?alt:"";const v=$("view"),i=v.querySelector("img");i.src=got.get(id)||img(id);i.alt=alt;v.querySelector("a").href=got.get(id)||img(id);v.querySelector("a").download="picture";place();v.hidden=false;history.pushState({view:1},"")}
function place(){const i=$("view").querySelector("img");if(view.s<=1){view.s=1;view.x=view.y=0}i.style.transform="translate("+view.x+"px,"+view.y+"px) scale("+view.s+")"}
function unlook(){$("view").hidden=true;view=null}
{const st=document.querySelector(".stage");let tap=0;
 const zoom=(f,cx,cy)=>{const r=st.getBoundingClientRect(),ox=cx-r.left-r.width/2,oy=cy-r.top-r.height/2,s=Math.min(8,Math.max(1,view.s*f)),k=s/view.s;view.x=ox-(ox-view.x)*k;view.y=oy-(oy-view.y)*k;view.s=s;place()};
 st.onpointerdown=e=>{view.p.set(e.pointerId,e);try{st.setPointerCapture(e.pointerId)}catch(_){}if(view.p.size===1){if(e.timeStamp-tap<300){view.s>1?(view.s=1,place()):zoom(2.5,e.clientX,e.clientY);tap=0}else tap=e.timeStamp}};
 st.onpointermove=e=>{const was=view&&view.p.get(e.pointerId);if(!was)return;const o=[...view.p.values()].find(x=>x.pointerId!==e.pointerId);
  if(o){const d=(a,b)=>Math.hypot(a.clientX-b.clientX,a.clientY-b.clientY);zoom(d(e,o)/Math.max(1,d(was,o)),(e.clientX+o.clientX)/2,(e.clientY+o.clientY)/2);tap=0}
  else if(view.s>1){view.x+=e.clientX-was.clientX;view.y+=e.clientY-was.clientY;place()}view.p.set(e.pointerId,e)};
 st.onpointerup=st.onpointercancel=e=>view&&view.p.delete(e.pointerId);
 st.addEventListener("wheel",e=>{e.preventDefault();zoom(e.deltaY<0?1.2:1/1.2,e.clientX,e.clientY)},{passive:false})}
$("viewclose").onclick=()=>history.back();addEventListener("popstate",()=>{if(view)unlook();else if(path){const n=Math.min((history.state&&history.state.set)||0,path.length-1);untip();while(path.length>n)outOf(path.pop());if(path.length){if(next&&path.length===1){outOf(path[0]);path[0]=next}next=null;drawSet();if(!desk())come(-1)}else leave()}});

// ---- dictation: recorded here, written down on the PC, never kept --------------------------------------------------
async function mic(){if(live){converse(false);return}if(rec){rec.stop();return}
 if(!navigator.mediaDevices){note("The microphone needs QwkChat's https address (on the PC: Settings › Remote access).");return}
 let s;try{s=await navigator.mediaDevices.getUserMedia({audio:{echoCancellation:true,noiseSuppression:true,channelCount:1}})}catch(e){note("The microphone wasn't allowed.");return}
 const parts=[],m=new MediaRecorder(s);rec=m;m.ondataavailable=e=>parts.push(e.data);const t=setTimeout(()=>m.state!=="inactive"&&m.stop(),120000);
 m.onstop=async()=>{clearTimeout(t);s.getTracks().forEach(x=>x.stop());rec=null;$("mic").className="icon";$("mic").disabled=true;$("status").textContent="Writing it down…";
  try{const wav=await toWav(new Blob(parts,{type:m.mimeType}));if(chat&&chat.hears_itself){const r=await post("api/attach",wav,"audio/wav");if(!r.ok)note("It couldn't be added.");$("mic").disabled=false;if(chat)render();return}const r=await post("api/hear",wav,"audio/wav"),j=await r.json().catch(()=>({}));if(!r.ok)note(j.error||"It couldn't be written down.");else if(j.text){const i=$("input");i.value=(i.value.trim()?i.value.trimEnd()+" ":"")+j.text;grow()}else note("Nothing was understood.")}catch(e){note("It couldn't be written down.")}
  $("mic").disabled=false;if(chat)render()};
 m.start();$("mic").className="icon rec";render()}
async function toWav(blob){const A=new(window.AudioContext||window.webkitAudioContext)(),b=await A.decodeAudioData(await blob.arrayBuffer());A.close();const n=Math.ceil(b.duration*16000),o=new OfflineAudioContext(1,n,16000),q=o.createBufferSource();q.buffer=b;q.connect(o.destination);q.start();return pcm((await o.startRendering()).getChannelData(0))}

// ---- conversation: it listens until you've said something, sends it, and listens again after the answer -----------------
let live=null;
async function converse(on){if(!on){liveOff();set({talk:false});return}unlock();if(!navigator.mediaDevices){note("Conversation needs QwkChat's https address (on the PC: Settings › Remote access).");return}
 let s;try{s=await navigator.mediaDevices.getUserMedia({audio:{echoCancellation:true,noiseSuppression:true,autoGainControl:true,channelCount:1}})}catch(e){note("The microphone wasn't allowed.");return}
 set({talk:true});shut();const A=new(window.AudioContext||window.webkitAudioContext)();await A.resume().catch(()=>{});const src=A.createMediaStreamSource(s),p=A.createScriptProcessor(4096,1,1),L=live={s,A,p,floor:.004,said:false,busy:false,buf:[],pre:[],loud:0,still:0};
 // (a block is about a tenth of a second)
 p.onaudioprocess=e=>{e.outputBuffer.getChannelData(0).fill(0);if(live!==L)return;const f=new Float32Array(e.inputBuffer.getChannelData(0)),t=f.length/A.sampleRate;let q=0;for(const x of f)q+=x*x;const v=Math.sqrt(q/f.length);
  if(L.busy||!chat||chat.streaming||chat.reading>=0||voice.turn||performance.now()-ended<500||document.hidden){L.buf=[];L.pre=[];L.loud=L.still=0;if(L.said){L.said=false;talking()}return}
  const on=v>Math.max(.01,L.floor*3.2);if(!on)L.floor=L.floor*.95+v*.05;
  if(!L.said){L.pre.push(f);if(L.pre.length>5)L.pre.shift();L.loud=on?L.loud+t:0;if(L.loud>.15){L.said=true;L.buf=L.pre.slice();L.still=0;talking()}return}
  L.buf.push(f);L.still=on?0:L.still+t;if(L.still>1||L.buf.length*t>60){const b=L.buf;L.buf=[];L.pre=[];L.said=false;L.loud=0;if((b.length*t-L.still)>.35)heard(b,A.sampleRate,L);talking()}};
 src.connect(p);p.connect(A.destination);talking()}
function liveOff(){if(!live)return;const L=live;live=null;try{if(navigator.audioSession)navigator.audioSession.type="playback"}catch(e){}L.s.getTracks().forEach(t=>t.stop());L.p.disconnect();L.A.close().catch(()=>{});talking()}
async function heard(parts,rate,L){L.busy=true;talking();try{const n=parts.reduce((a,f)=>a+f.length,0),all=new Float32Array(n);let at=0;for(const f of parts){all.set(f,at);at+=f.length}const k=rate/16000,out=new Float32Array(Math.floor(n/k));for(let i=0;i<out.length;i++){const a=Math.floor(i*k),b=Math.max(a+1,Math.floor((i+1)*k));let s=0;for(let j=a;j<b&&j<n;j++)s+=all[j];out[i]=s/(b-a)}
  const wav=pcm(out);if(chat.hears_itself){const r=await post("api/attach",wav,"audio/wav");if(r.ok){for(let i=0;i<40&&!(chat&&(chat.clips||[]).some(c=>!c.working));i++)await new Promise(f=>setTimeout(f,100));await post("api/send",{text:""})}}
  else{const r=await post("api/hear",wav,"audio/wav"),j=await r.json().catch(()=>({}));if(!r.ok)note(j.error||"It couldn't be written down.");else if(j.text&&j.text.trim())await post("api/send",{text:j.text})}}catch(e){note("That couldn't be sent.")}
 // (until the answer has begun, so it doesn't hear the silence before it as its turn)
 setTimeout(()=>{L.busy=false;talking()},700)}
function pcm(f){const n=f.length,d=new DataView(new ArrayBuffer(44+n*2)),w=(p,t)=>[...t].forEach((c,i)=>d.setUint8(p+i,c.charCodeAt(0)));w(0,"RIFF");d.setUint32(4,36+n*2,true);w(8,"WAVEfmt ");d.setUint32(16,16,true);d.setUint16(20,1,true);d.setUint16(22,1,true);d.setUint32(24,16000,true);d.setUint32(28,32000,true);d.setUint16(32,2,true);d.setUint16(34,16,true);w(36,"data");d.setUint32(40,n*2,true);f.forEach((x,i)=>d.setInt16(44+i*2,Math.max(-1,Math.min(1,x))*32767,true));return d.buffer}

// ---- pairing, and the poll ----------------------------------------------------------------------------------------
// what the PC wants from this device: a code, the password, or nothing (guest mode, or the code is off)
let asks={code:true},signing=false,full=false,waits=null;
// (what an older request is still waiting for was asked as someone else)
function again(){signing=false;full=false;version=0;chat=null;own=null;over=0;$("pairerr").textContent="";$("code").value="";$("code").blur();$("pair").hidden=true;if(waits)waits.abort()}
const letIn=b=>fetch("api/pair",{method:"POST",headers:{"X-QC":"1","Content-Type":"application/json"},credentials:"same-origin",body:JSON.stringify(b)});
// from guest to yourself: straight in when the PC knows this device, else with the code or the password
async function signIn(){signing=true;try{const r=await fetch("api/ways",{credentials:"same-origin"});if(r.ok)asks=await r.json();if(asks.open&&(await letIn({})).ok)return again()}catch(e){}showPair(asks)}
function pairView(){if(asks.invite){$("pair").hidden=false;$("app").hidden=true;$("pair").querySelector("h1").textContent="QwkChat";$("pairtext").textContent=location.hash.length>1?"":"You need an invite link to chat here.";$("pairform").hidden=$("asguest").hidden=$("pairhelp").hidden=true;return}
 const a=asks,both=a.code!==false&&a.password,only=a.code===false;$("pair").hidden=false;$("app").hidden=true;
 $("pair").querySelector("h1").textContent=a.guest?"Sign in":"Pair this device";
 $("pairtext").textContent=only?(a.password?"Type the password of your saved chats.":"This device can't sign in yet."):both?"Type the code from your PC, or the password of your saved chats.":"Type the code QwkChat shows on your PC.";
 $("pairhelp").querySelector("p").textContent=only&&!a.password?"The pairing code is off, and this device isn't in the PC's Tailscale account. On the PC, turn on a code: Settings › Remote access › Pairing. (A password only works over Tailscale or https.)":"On the PC: Settings › Remote access. If you set a code of your own, use that one.";$("pairhelp").hidden=only&&!!a.password;$("pairhelp").querySelector("summary").lastChild.textContent=only?"Why?":"Where is the code?";
 const c=$("code");c.inputMode=a.password?"text":"numeric";c.maxLength=a.password?200:16;c.type=a.password?"password":"text";c.placeholder=only?"Password":both?"Code or password":"123 456";c.autocomplete=a.password?"off":"one-time-code";$("pairform").hidden=only&&!a.password;$("asguest").hidden=!a.guest}
function showPair(a){if(a&&a.pair)asks=a;if($("pair").hidden){shut();slide(false);if(path)leave();own=null;isOwn=false;chat=null;shown=[];version=0;$("rows").replaceChildren();pairView();$("code").focus()}else pairView()}
async function enter(){// straight in, when nothing is asked
 const o={method:"POST",headers:{"X-QC":"1","Content-Type":"application/json"},credentials:"same-origin",body:"{}"};
 if(asks.open){const r=await fetch("api/pair",o);return r.ok}
 if(asks.invite&&location.hash.length<2){full=true;$("pairerr").textContent="";return false}
 if(asks.guest&&!signing){const r=await fetch("api/guest",asks.invite?{...o,body:JSON.stringify({invite:location.hash.slice(1)})}:o);if(r.ok){full=false;return true}const j=await r.json().catch(()=>({}));full=true;$("pairerr").textContent=j.error||"Guests aren't let in right now."}return false}
$("asguest").onclick=async()=>{signing=false;$("pairerr").textContent="";version=0;if(chat){pairOff();return}if(await enter())version=0};
const pairOff=()=>{$("pair").hidden=true;$("app").hidden=false;render()};
$("pairform").onsubmit=async e=>{e.preventDefault();const t=$("code").value.trim(),code=asks.code!==false&&(!asks.password||/^[\d\s]{1,16}$/.test(t));
 let r;try{r=await letIn(code?{code:t}:{password:$("code").value})}catch(_){$("pairerr").textContent="Can't reach the PC.";return}
 if(r.ok)again();else{const j=await r.json().catch(()=>({}));$("pairerr").textContent=j.error||"Couldn't pair."}};
// the saved chats are locked: their password opens them here, too
function locked(c){chat=null;lastColors=c.colors;colorsNow();liveOff();quiet();shut();slide(false);if(path)leave();$("app").hidden=true;$("lock").hidden=false;const p=$("lock").querySelectorAll("p");p[0].textContent=c.hint;p[1].textContent=c.error;$("lockform").hidden=/on the PC/.test(c.hint);$("lockform").querySelector("button").disabled=c.working}
$("lockform").onsubmit=async e=>{e.preventDefault();const p=$("lockpass");await mine({do:"unlock",password:p.value});p.value="";if(wrong)$("lock").querySelectorAll("p")[1].textContent=wrong};
async function poll(){for(;;){try{waits=new AbortController();const r=await fetch("api/state?since="+version+(chat&&chat.chat_id?"&chat="+chat.chat_id:""),{credentials:"same-origin",signal:waits.signal});
 if(r.status===401){asks=await r.json().catch(()=>asks);if(await enter()){version=0;continue}showPair(asks);await new Promise(f=>setTimeout(f,full?5000:1200));continue}if(!r.ok)throw 0;
 const j=await r.json();if(signing&&j.chat&&j.chat.guest){version=j.version;chat=j.chat;continue}$("pair").hidden=true;$("app").hidden=false;isOwn=!!j.own;if(isOwn&&!own)mine({quiet:true});if(j.version===version&&chat)continue;if(j.chat&&j.rows&&!Array.isArray(j.rows)){const same=chat&&chat.chat_id===j.chat.chat_id,l=same?chat.real.slice(0,j.count):[];for(const i in j.rows)l[+i]=j.rows[i];let whole=l.length===j.count;for(let i=0;i<j.count&&whole;i++)whole=!!l[i];if(!whole){version=0;chat=null;continue}j.chat.real=j.chat.rows=l}
 version=j.version;if(j.chat&&j.chat.locked){locked(j.chat);continue}$("lock").hidden=true;if(!j.chat||!chat||j.chat.chat_id!==chat.chat_id){openT.clear();editing=null;stick=true;if(playing){snd.pause();playing=null}forgetPictures();if(isOwn&&own)look2()}const was=chat;chat=j.chat;if(sent!==null){const t=sent;sent=null;if(!chat.streaming&&!chat.rows.some(r=>r.role==="user"&&r.text===t.trim())&&!$("input").value){$("input").value=t;grow()}}if(was&&was.streaming&&!chat.streaming&&isOwn&&(sideOn||chat.theater))look2();if(live&&!chat.talk)liveOff();render()}
 catch(e){if(e.name==="AbortError")continue;$("status").textContent="Can't reach the PC. Trying again…";$("status").className="";await new Promise(f=>setTimeout(f,2500))}}}

$("send").replaceChildren(icon("up"));$("add").replaceChildren(icon("plus"));$("setback").replaceChildren(icon("back"));$("side").inert=true;$("mic").replaceChildren(icon("mic"));$("down").replaceChildren(icon("down"));
$("menu").replaceChildren(icon("menu"));$("menu").onclick=()=>chat&&(desk()?foldSide(!folded):slide(true));$("setclose").replaceChildren(icon("x"));$("setclose").onclick=$("setshade").onclick=outside;for(const t of [big,window])t.addEventListener(t===big?"change":"resize",relay);layout();$("pill").onclick=()=>{if(!chat)return;open(traySheet);if(isOwn)mine({quiet:true})};$("who").onclick=()=>{if(!chat)return;if(isOwn&&desk()){open(whoMenu);mine({quiet:true})}else if(isOwn)enterSet("who");else open(whoSheet)};$("talkstop").onclick=hush;$("talkoff").onclick=()=>speakHere(false);$("talkplay").onclick=()=>{unlock();setTimeout(talking,200)};$("ring").onclick=()=>chat&&open(usageSheet);$("shade").onclick=shut;$("new").onclick=fresh;$("mic").onclick=mic;$("send").onclick=send;
$("note").lastElementChild.onclick=()=>{if(editing!==null){editing=null;$("input").value="";grow()}note("")};
$("down").onclick=()=>{stick=true;$("log").scrollTo({top:$("log").scrollHeight,behavior:"smooth"})};
$("log").addEventListener("scroll",()=>{const l=$("log"),far=l.scrollHeight-l.scrollTop-l.clientHeight;stick=far<70;$("down").hidden=far<260},{passive:true});
$("input").oninput=grow;$("input").addEventListener("keydown",e=>{if(e.key==="Enter"&&!e.shiftKey&&!touch&&!e.isComposing){e.preventDefault();send()}});
$("input").addEventListener("paste",e=>{const f=[...e.clipboardData.files].filter(x=>x.type.startsWith("image/"));if(f.length){e.preventDefault();add(f)}});
// (the phone's own menu opens where the button is: first the keyboard goes, and the button comes down with the box)
$("add").onclick=()=>{if(!chat)return;if(chat.compose==="chat"&&!chat.can_attach&&!chat.takes_sound&&!chat.takes_video)return note(chat.attach_tip||"This model can't read pictures.");
 const vv=window.visualViewport;if(!vv||!(typing()||(touch&&document.activeElement===$("input")))){$("file").click();return}let done=false;const go=()=>{if(done)return;done=true;vv.removeEventListener("resize",go);setTimeout(()=>$("file").click(),60)};vv.addEventListener("resize",go);$("input").blur();setTimeout(go,450)};
async function add(files){for(const f of files){const big=/^(audio|video)\//.test(f.type);if(f.size>(big?150:30)*1048576){note("That file is too large to send from here (at most "+(big?150:30)+" MB). Attach it on the PC.");continue}if(big)note("Sending “"+f.name+"”…");const r=await post("api/attach",f,f.type||"application/octet-stream",f.name);if(big&&r.ok)note("")}}
$("file").onchange=async()=>{await add([...$("file").files]);$("file").value=""};
addEventListener("keydown",e=>{if(e.key==="Escape"){if(view||(path&&!sheet))history.back();else if(sheet)shut();else slide(false)}});
addEventListener("pagehide",liveOff);
document.addEventListener("click",e=>{const a=e.target.closest("a[target=_blank]");if(!a||a.dataset.sure)return;e.preventDefault();sure("Open this link?\n"+a.href,"Open",false).then(y=>{if(y){a.dataset.sure=1;a.click();delete a.dataset.sure}})});
// the keyboard on an iPhone covers the page instead of making it smaller: follow the part that's seen
// (`--top` and `--h`: where that part is and how high. Its height alone doesn't tell whether a keyboard is up: some
// phones make the window smaller along with it, so the highest it has been is kept to compare)
// An iPhone puts the cursor where the box was before the keyboard came, and there it isn't seen. Once all is still,
// the selection is set anew, which draws it in its place.
let calm=0;const composing=()=>$("input").dataset.ime==="1";
function settle(){clearTimeout(calm);if(touch)calm=setTimeout(recaret,140)}
function recaret(){const i=$("input");if(document.activeElement!==i||composing())return;const a=i.selectionStart,b=i.selectionEnd;if(a!==b)return;
 if(!i.value){i.value=" ";i.setSelectionRange(1,1);void i.offsetHeight;i.value="";i.setSelectionRange(0,0)}else{i.setSelectionRange(a?a-1:1,a?a-1:1);void i.offsetHeight;i.setSelectionRange(a,a)}}
$("input").addEventListener("compositionstart",()=>$("input").dataset.ime="1");$("input").addEventListener("compositionend",()=>$("input").dataset.ime="");
$("input").addEventListener("focus",()=>{settle();if(touch)setTimeout(recaret,650)});
let tall=0,wide=0;const typing=()=>!!window.visualViewport&&visualViewport.scale<1.05&&tall-visualViewport.height>120;
if(window.visualViewport){const f=()=>{const R=document.documentElement.style,v=visualViewport;if(v.width!==wide){wide=v.width;tall=0}if(v.scale<1.05)tall=Math.max(tall,v.height);R.setProperty("--h",v.height+"px");R.setProperty("--top",v.offsetTop+"px");document.body.classList.toggle("low",v.height<=520);settle();const a=document.activeElement;if(!sheet&&!path){scrollTo(0,0);if(stick)bottom()}else if(a&&typing()&&/^(INPUT|TEXTAREA)$/.test(a.tagName))setTimeout(()=>a.scrollIntoView({block:"nearest"}),60)};visualViewport.addEventListener("resize",f);visualViewport.addEventListener("scroll",f);f()}
new ResizeObserver(foot).observe(document.querySelector("footer"));addEventListener("resize",()=>{if(chat)pill()});addEventListener("hashchange",()=>{if(asks.invite)again()});
// (what this address lets in, first: the page looks different to an invited friend)
fetch("api/ways",{credentials:"same-origin"}).then(async r=>{if(r.ok)asks=await r.json()}).catch(()=>{}).then(poll);
