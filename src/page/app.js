"use strict";
// QwkChat's page for phones and other PCs. It shows the chat that's open on the PC and keeps nothing: no storage, no
// outside addresses. The chat comes as JSON from api/state (a long poll); only rows that changed are drawn again.
const $=id=>document.getElementById(id);
let version=0,chat=null,shown=[],stick=true,openT=new Set(),openH=new Set(),sheet=null,editing=null,aloud=false,rec=null,view=null;
const touch=matchMedia("(pointer:coarse)").matches;
// (the same drawings as the window's, from ui/icons)
const P={back:'<path d="M12.500 4.500L7 10l5.500 5.500"/>',folder:'<path d="M3 6.300c0-.9.700-1.600 1.600-1.600h3l1.700 1.900h6.100c.9 0 1.600.7 1.600 1.600v5.900c0 .9-.7 1.600-1.600 1.600H4.600c-.9 0-1.600-.7-1.600-1.600z"/>',sliders:'<path d="M3 6.500h7.500M15 6.500h2M3 13.500h2M9.500 13.500H17"/><circle cx="12.700" cy="6.500" r="2.100"/><circle cx="7.300" cy="13.500" r="2.100"/>',sun:'<circle cx="10" cy="10" r="3.400"/><path d="M10 2.800v1.400M10 15.800v1.400M2.800 10h1.400M15.800 10h1.400M4.900 4.900l1 1M14.100 14.100l1 1M4.900 15.100l1-1M14.100 5.900l1-1"/>',plus:'<path d="M10 4v12M4 10h12"/>',up:'<path d="M10 16V4.5M5 9.2 10 4.2l5 5"/>',stop:'<rect x="5" y="5" width="10" height="10" rx="2" fill="currentColor" stroke="none"/>',clip:'<path d="M15.5 9.5l-5.8 5.8a3.6 3.6 0 0 1-5.1-5.1l6.2-6.2a2.4 2.4 0 0 1 3.4 3.4l-6 6a1.2 1.2 0 0 1-1.7-1.7l5.5-5.5"/>',mic:'<path d="M10 2.8a2.4 2.4 0 0 1 2.4 2.4v4.4a2.4 2.4 0 0 1-4.8 0V5.2A2.4 2.4 0 0 1 10 2.8zM4.8 9.6a5.2 5.2 0 0 0 10.4 0M10 14.8v2.6"/>',globe:'<circle cx="10" cy="10" r="6.8"/><path d="M3.4 8h13.2M3.4 12h13.2M10 3.2c-1.9 2-2.8 4.3-2.8 6.8s.9 4.8 2.8 6.8c1.9-2 2.8-4.3 2.8-6.8S11.9 5.2 10 3.2z"/>',pic:'<path d="M3 4h14v12H3z M3 13.500l4-4 3.500 3.500 2.500-2.500 4 4"/><circle cx="12.800" cy="7.300" r="1.100"/>',speak:'<path d="M3.5 7.5h2.8L10 4.3c.5-.4 1.2 0 1.2.6v10.2c0 .6-.7 1-1.2.6l-3.7-3.2H3.5c-.6 0-1-.4-1-1v-3c0-.6.4-1 1-1z" fill="currentColor" stroke="none"/><path d="M13.6 7.2a4 4 0 0 1 0 5.6M15.6 5.2a6.8 6.8 0 0 1 0 9.6"/>',play:'<path d="M6 4.2v11.6c0 .6.7 1 1.2.7l9-5.8c.5-.3.5-1 0-1.3l-9-5.8C6.7 3.2 6 3.6 6 4.2z" fill="currentColor" stroke="none"/>',copy:'<rect x="7" y="7" width="9.5" height="9.5" rx="2"/><path d="M13 7V5.2c0-.9-.7-1.7-1.7-1.7H5.2c-.9 0-1.7.7-1.7 1.7v6.1c0 .9.7 1.7 1.7 1.7H7"/>',again:'<path d="M15.8 10a5.8 5.8 0 1 1-1.7-4.1l1.7 1.7M15.8 3.9v3.7h-3.7"/>',edit:'<path d="M12.6 4.4l3 3L7.3 15.7l-3.6.6.6-3.6zM11 6l3 3"/>',right:'<path d="M7.5 5l5 5-5 5"/>',chev:'<path d="M5 7.5l5 5 5-5"/>',fold:'<path d="M16.800 3.200L11.900 8.100M11.900 4.200v3.900h3.900M3.200 16.800l4.900-4.900M8.100 15.800v-3.900H4.200"/>',trash:'<path d="M3.5 5.5h13M8 5.5V4c0-.6.4-1 1-1h2c.6 0 1 .4 1 1v1.5M5.2 5.5l.7 10.2c0 .7.6 1.3 1.3 1.3h5.6c.7 0 1.3-.6 1.3-1.3l.7-10.2"/>',talk:'<path d="M3 8.5v3M6.5 6v8M10 3.5v13M13.5 6v8M17 8.5v3"/>',menu:'<path d="M3.2 5h13.6M3.2 10h13.6M3.2 15h8.6"/>',chat:'<path d="M4 5.5c0-1 .8-1.8 1.8-1.8h8.4c1 0 1.8.8 1.8 1.8v6c0 1-.8 1.8-1.8 1.8H9l-3.4 2.8v-2.8h0c-1 0-1.6-.8-1.6-1.8z"/>',agent:'<g><circle cx="10" cy="7" r="3.2"/><path d="M3.8 17c.7-3.2 3.2-5 6.2-5s5.5 1.8 6.2 5"/></g>',laptop:'<rect x="4" y="4" width="12" height="8.600" rx="1.800"/><path d="M2.200 15.800h15.600"/>',lock:'<rect x="4.5" y="9" width="11" height="8" rx="2"/><path d="M7 9V6.5a3 3 0 0 1 6 0V9"/>',save:'<path d="M10 3.5v8.7M6.4 8.8l3.6 3.6 3.6-3.6M4 15.8h12"/>',down:'<path d="M10 4v11.500M5 10.800l5 5 5-5"/>',check:'<path d="M4.200 10.500l3.800 3.800 7.800-8.200"/>',think:'<path d="M7.800 14.200h4.400M8.500 17h3M7.800 14.200c0-1.200-.3-1.800-1-2.500a4.700 4.700 0 1 1 6.400 0c-.7.7-1 1.300-1 2.500"/>',out:'<path d="M8 4.500H5.300A1.300 1.300 0 0 0 4 5.800v8.900A1.300 1.300 0 0 0 5.300 16h8.900a1.300 1.300 0 0 0 1.300-1.300V12M11.500 4H16v4.500M15.700 4.300L9.500 10.500"/>'};
const icon=n=>{const t=document.createElement("template");t.innerHTML='<svg viewBox="0 0 20 20" aria-hidden="true">'+P[n]+"</svg>";return t.content.firstChild};
function el(tag,cls,...kids){const e=document.createElement(tag);if(cls)e.className=cls;e.append(...kids.filter(k=>k!==null&&k!==undefined&&k!==""));return e}
function button(cls,label,ic,fn){const b=el("button",cls,ic?icon(ic):null);b.type="button";b.setAttribute("aria-label",label);b.title=label;b.onclick=fn;return b}
const safeUrl=u=>/^(https?:\/\/|mailto:)/i.test(u)?u:null,img=id=>"api/img?id="+id;
const darkNow=matchMedia("(prefers-color-scheme:dark)");function colorsNow(){const c=chat&&chat.colors;if(!c)return;const o=c[darkNow.matches?"dark":"light"];const h=document.documentElement;for(const k in o)h.style.setProperty(/^--(bg|card|code)$/.test(k)?k+"0":k,o[k]);h.classList.toggle("temp",chat.mode==="Temporary");for(const m of document.querySelectorAll("meta[name=theme-color]"))m.content=getComputedStyle(document.body).backgroundColor}darkNow.addEventListener("change",colorsNow);
async function post(path,body,type,name){const o={method:"POST",headers:{"X-QC":"1"},credentials:"same-origin"};if(body!==undefined){o.body=type?body:JSON.stringify(body);o.headers["Content-Type"]=type||"application/json";if(name)o.headers["X-Name"]=encodeURIComponent(name)}
 try{const r=await fetch(path,o);if(r.status===401)showPair(await r.clone().json().catch(()=>({})));return r}catch(e){note("Can't reach the PC.");return new Response(null,{status:503})}}
const set=o=>post("api/settings",o);
let noteT;function note(t){$("note").hidden=!t;$("note").firstElementChild.textContent=t||"";clearTimeout(noteT);if(t&&!editing)noteT=setTimeout(()=>note(""),6000);foot()}

// ---- sound: one at a time, on this device -------------------------------------------------------------------------
const snd=new Audio();let playing=null,want=null;
snd.onended=snd.onerror=()=>{playing=null;marks()};
// (a phone lets a page play sound by itself only after it played some at a tap: this is a moment of silence)
function unlock(){if(!playing){snd.src="api/silence";snd.play().catch(()=>{})}}
function play(id){if(playing===id){snd.pause();playing=null}else{playing=id;snd.src=img(id);snd.play().catch(()=>{playing=null;marks();note("Tap the speaker to hear it.")})}marks()}
function listen(i){const r=chat.rows[i];if(want===i){want=null;post("api/listen",{n:-1});marks();return}if(r&&r.voice){play(r.voice);return}unlock();want=i;marks();post("api/listen",{n:i})}
function marks(){for(const b of document.querySelectorAll("[data-snd]")){const on=b.dataset.snd===playing;b.replaceChildren(icon(on?"stop":"play"))}
 for(const b of document.querySelectorAll("[data-row]")){const i=+b.dataset.row,r=chat&&chat.rows[i],on=want===i||(r&&r.voice&&playing===r.voice);b.classList.toggle("on",!!on);b.replaceChildren(icon(on?"stop":"speak"))}}

// ---- the chat ----------------------------------------------------------------------------------------------------
function copy(text,b){const ok=()=>{b.replaceChildren(icon("check"));setTimeout(()=>b.replaceChildren(icon("copy")),1200)};
 if(navigator.clipboard&&isSecureContext){navigator.clipboard.writeText(text).then(ok,()=>note("Couldn't copy."));return}
 const t=el("textarea");t.value=text;t.style.position="fixed";t.style.opacity="0";document.body.append(t);t.select();document.execCommand("copy")?ok():note("Couldn't copy.");t.remove()}
function pics(ids,alt){if(!ids||!ids.length)return null;return el("div","pics",...ids.map(id=>{const i=el("img");i.src=img(id);i.alt=alt;i.loading="lazy";i.onload=()=>{if(stick)bottom()};const b=el("button",null,i);b.type="button";b.setAttribute("aria-label","Look at the picture");b.onclick=()=>look(id,alt);return b}))}
function fold(key,label,text,cls){const d=el("details",cls,el("summary",null,icon("right"),label),el("div","thought",text));d.open=openT.has(key);
 d.ontoggle=()=>{d.open?openT.add(key):openT.delete(key)};
 // (folding from far down keeps the reader where the thought was)
 d.firstChild.addEventListener("click",()=>{if(d.open&&d.getBoundingClientRect().top<$("log").getBoundingClientRect().top)requestAnimationFrame(()=>d.scrollIntoView({block:"start"}))});return d}
function html(h){const d=el("div","md");d.innerHTML=h;
 for(const a of d.querySelectorAll("a")){if(!safeUrl(a.getAttribute("href")||""))a.removeAttribute("href");else{a.rel="noopener noreferrer";a.target="_blank"}}
 for(const p of d.querySelectorAll("pre")){const w=el("div","pre"),b=button(null,"Copy the code","copy",()=>copy(p.textContent,b));p.replaceWith(w);w.append(p,b)}
 for(const t of d.querySelectorAll("table")){const w=el("div","scroll");t.replaceWith(w);w.append(t)}return d}
function sentClip(m){const b=el("button","clip mine"),ic=el("i");if(m.sound){ic.dataset.snd=m.sound;b.onclick=()=>play(m.sound)}else ic.append(icon("pic"));b.type="button";
 b.append(ic,...m.pics.slice(0,3).map(id=>{const im=el("img");im.src=img(id);im.alt="";return im}),el("span",null,el("b",null,m.name),el("small",null,m.label)));return b}
function row(r,i,last){
 const old=r.faded?" old":"";
 if(r.role==="user"){const d=el("div","u"+old,pics(r.images,"Your picture"),...(r.media||[]).map(sentClip),r.text?el("div","bub",r.text):null);
  if(r.aside)d.append(el("div","small",r.aside+" · not sent to the model"));
  else if(!r.faded&&(r.text||(r.media||[]).length)&&!chat.streaming){const c=button(null,"Copy","copy",()=>copy(r.text,c));d.append(el("div","acts",c,button(null,"Edit and send again","edit",()=>edit(i,r.text))))}
  return d}
 if(r.role==="sub"){const k="w"+i,d=el("details","work"+old,el("summary",null,r.streaming?el("i","spin"):icon("right"),r.label));d.open=!!r.ask||openT.has(k);d.ontoggle=()=>{d.open?openT.add(k):openT.delete(k)};
  const b=el("div","in");if(r.ask)d.querySelector("summary").lastChild.textContent=r.ask_title+"?";if(r.task)b.append(el("small",null,r.change?"Change":r.code?"Code":"Task"),el(r.code?"pre":"div",r.code?null:"thought",r.task));if(r.thinking)b.append(el("small",null,"Thinking"),el("div","thought",r.thinking));if(r.html)b.append(el("small",null,r.change?"Result":r.code?"Output":"Answer"),html(r.html));d.append(b);
  if(r.ask){const go=(t,yes,c)=>{const x=el("button",c,t);x.type="button";x.onclick=()=>{for(const y of x.parentNode.children)y.disabled=true;post("api/allow",{ask:r.ask,yes})};return x};b.append(el("div","ask",go("Allow",true,"yes"),go("Don't",false)))}
  return r.note?el("div",null,d,el("div","warn",r.note)):d}
 if(r.role==="tool"){if(!r.links.length)return r.text?el("div","small"+old,r.text):null;
  return el("div","src"+old,el("span","small","Sources"),...r.links.map((l,k)=>{const a=el("a",null,(k+1)+". "+(l.title||l.url));const u=safeUrl(l.url);if(u){a.href=u;a.rel="noopener noreferrer";a.target="_blank"}return a}))}
 const d=el("div","a"+old);
 if(r.aside)d.append(el("div","small",r.aside+" · not sent to the model"));
 if(r.speaker)d.append(el("div","who",r.speaker));
 if(r.thinking)d.append(fold(i,r.thinking_label,r.thinking));
 const p=pics(r.images,"Picture made here");if(p){d.append(p);if(chat.can_change&&!chat.streaming&&!chat.guest)d.append(el("div","acts",button(null,"Change this picture","edit",()=>{post("api/change",{n:i,k:r.images.length-1});if(chat.compose==="chat"&&!$("input").value.trim())$("input").value="/image ";$("input").focus();grow()})))}
 if(r.clip){const id=r.clip.id,ic=el("i");ic.dataset.snd=id;const b=el("button","clip",ic,"Play · "+r.clip.label);b.type="button";b.onclick=()=>play(id);d.append(b)}
 if(r.html)d.append(html(r.html));
 if(r.search)d.append(el("div","small",r.search));
 if(r.drawing&&chat.preview){const im=el("img","draw");im.src="api/preview?v="+chat.preview;im.alt="The picture so far";im.onload=()=>{if(stick)bottom()};d.append(im)}
 if(r.streaming&&!r.html)d.append(el("div","dots",el("i"),el("i"),el("i")));
 if(r.note)d.append(el("div","warn",r.note));
 if(r.html&&!r.streaming&&!r.aside){const c=button(null,"Copy","copy",()=>copy(d.querySelector(".md").innerText,c)),a=el("div","acts",c);
  if(chat.can_speak){const s=button(null,"Listen here","speak",()=>listen(i));s.dataset.row=i;a.append(s)}
  if(last&&!chat.streaming&&chat.compose==="chat")a.append(button(null,"Answer again","again",()=>post("api/again",{n:i})));
  if(r.stats)a.append(el("span",null,r.stats));d.append(a)}
 return d.childNodes.length?d:null}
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
function empty(){const temp=chat.mode==="Temporary",c=chat.compose,line=chat.guest?"Yours alone, and never saved":temp?"Not saved, and wiped when it's closed":"Saved on your PC";
 return el("div","empty",scene(c!=="chat"?c:temp?"hush":KINDS[kind]),el("b",null,c==="picture"?"Your pictures show up here":c==="speech"?"What it says shows up here":temp&&!chat.guest?"Just between us":"What's on your mind?"),el("span",null,icon(temp?"lock":"save"),line))}
const bottom=()=>{const l=$("log");l.scrollTop=l.scrollHeight};
function render(){
 const box=$("rows"),none=!chat;$("input").disabled=none;
 if(none){shown=[];box.replaceChildren(el("div","empty",scene("hush"),el("b",null,"Nothing is open"),el("span",null,"Open or unlock a chat on your PC")));$("title").textContent="QwkChat";$("ring").hidden=$("new").hidden=$("menu").hidden=$("add").hidden=$("pill").hidden=$("mic").hidden=true;slide(false);if(path)leave();$("send").disabled=true;$("status").textContent="";$("chips").replaceChildren();return}
 colorsNow();$("menu").hidden=false;
 const temp=chat.mode==="Temporary";$("title").textContent=chat.title||(chat.guest?"Guest chat":chat.compose==="picture"?"Pictures":chat.compose==="speech"?"Speech":temp?"Temporary chat":"New chat");document.title=(chat.title?chat.title+" · ":"")+"QwkChat";
 // rows: one that's the same as before keeps its elements (its pictures, its open thoughts, the selection)
 const list=[];if(chat.summary)list.push({k:"s"+chat.summary,f:()=>fold("sum","Earlier messages, compacted",chat.summary,"compact")});
 const lastA=chat.rows.findLastIndex(r=>r.role==="assistant"&&!r.aside);
 chat.rows.forEach((r,i)=>{list.push({k:JSON.stringify(r)+(r.streaming||r.role==="user"||i===lastA?chat.streaming:"")+(i===lastA)+chat.can_speak+(r.drawing?chat.preview:""),f:()=>row(r,i,i===lastA)});
  if(r.compacted)list.push({k:"c"+r.compacted,f:()=>fold("c"+i,"Compacted: the model gets this summary",r.compacted,"compact")})});
 if(!list.length)list.push({k:"empty"+chat.mode+chat.compose,f:empty});
 let same=0;while(same<shown.length&&same<list.length&&shown[same].k===list[same].k)same++;
 for(const s of shown.splice(same))s.e&&s.e.remove();
 for(const x of list.slice(same)){const e=x.f();if(e)box.append(e);shown.push({k:x.k,e})}
 if(stick)bottom();
 // around it
 const full=chat.level||0,C=2*Math.PI*15;$("ring").hidden=!chat.context_used;
 if(chat.context_used){$("ring").innerHTML='<svg viewBox="0 0 36 36"><circle class="t" cx="18" cy="18" r="15"/><circle class="v" cx="18" cy="18" r="15" stroke-dasharray="'+(C*Math.max(full,.004)).toFixed(1)+" "+C.toFixed(1)+'"/></svg>';$("ring").append(el("span",null,chat.context_text));$("ring").className="icon"+(full>.85?" hot":full>.7?" warm":"")}
 $("new").hidden=false;$("new").disabled=chat.streaming||!chat.rows.length;const nl=temp?"Clear this chat":"New chat";$("new").setAttribute("aria-label",nl);$("new").title=nl;$("new").replaceChildren(icon(temp?"trash":"plus"));
 $("status").textContent=rec?"Listening… tap the microphone when you're done":chat.status;$("status").className=chat.streaming||chat.compacting||rec?"busy":"";
 $("att").replaceChildren(...chat.attachments.map((id,i)=>{const im=el("img");im.src=img(id);im.alt="Attached picture";const x=el("button",null,"×");x.setAttribute("aria-label","Remove");x.onclick=()=>post("api/unattach",{n:i});return el("span",null,im,x)}),...(chat.clips||[]).map((c,i)=>{const x=el("button",null,"×");x.setAttribute("aria-label","Remove");x.onclick=()=>post("api/unclip",{n:i});return el("span","c",el("b",null,c.name),el("small",null,c.label),x)}));$("file").accept="image/*"+(chat.takes_sound?",audio/*":"")+(chat.takes_video?",video/*":"");
 $("input").placeholder=chat.compose==="picture"?(chat.attachments.length?"Say what to change…":"Describe a picture…"):chat.compose==="speech"?"What should it say?":chat.theater?"Direct the scene…":"Message…";
 $("add").hidden=chat.compose==="speech"||(chat.compose==="picture"&&!chat.can_attach)||!!chat.guest;$("mic").hidden=!chat.can_hear;chips();if(sideOn)side();sendState();marks();foot();
 // a reading that was asked for here (or every reply, with "Speak here" on)
 if(want!==null&&chat.rows[want]&&chat.rows[want].voice){const v=chat.rows[want].voice;want=null;playing=null;play(v)}
 if(want!==null&&chat.listen_failed){note(chat.listen_failed);want=null;marks()}
 if(sheet)sheet()}
let wasBusy=false;
function auto(){const busy=!!(chat&&chat.streaming);if(wasBusy&&!busy&&aloud&&chat.compose==="chat"){const i=chat.rows.length-1,r=chat.rows[i];if(r&&r.role==="assistant"&&r.html&&!r.aside)listen(i)}wasBusy=busy}
// beside the box: which model answers and how much it thinks, and what's turned on for this chat (a tap turns it off)
function chips(){const talk=chat.compose==="chat",p=$("pill"),c=[],lit=(label,ic,fn)=>{const b=button("icon lit",label+" is on. Tap to turn it off",ic,fn);c.push(b)};
 p.hidden=chat.guest?chat.models.length<2:!talk&&!isOwn;const lvl=talk&&!chat.guest&&!["Default",""].includes(chat.thinking)?chat.thinking:"";
 p.replaceChildren(...[el("b",null,talk?(chat.model_name||"Model"):"Options"),lvl?el("span",null,lvl):null,icon("chev")].filter(Boolean));p.setAttribute("aria-label",talk?"Model and thinking":"Options");
 if(talk&&!chat.guest){if(chat.search)lit("Web search","globe",()=>set({search:false}));if(chat.create&&chat.can_create)lit("Create","pic",()=>set({create:false}));if(aloud)lit("Speaking replies here","speak",()=>speakHere(false))}
 $("chips").replaceChildren(...c)}
function speakHere(on){aloud=on;if(on)unlock();else if(playing){snd.pause();playing=null}if(chat)render()}
function sendState(){const b=$("send"),stop=chat&&chat.streaming&&!(chat.theater&&$("input").value.trim());b.className="icon "+(stop?"stop":"main");b.replaceChildren(icon(stop?"stop":"up"));b.setAttribute("aria-label",stop?"Stop":"Send");b.disabled=!stop&&(!chat||(chat.clips||[]).some(c=>c.working)||(!$("input").value.trim()&&!chat.attachments.length&&!(chat.clips||[]).length))}
const foot=()=>document.documentElement.style.setProperty("--foot",document.querySelector("footer").offsetHeight+"px");
function grow(){const t=$("input");t.style.height="auto";t.style.height=t.scrollHeight+"px";sendState();foot()}
function edit(i,text){editing=i;$("input").value=text;note("Editing: this replaces the message and all after it.");$("input").focus();grow()}
async function send(){if(!chat)return;const t=$("input").value;if(chat.streaming&&!(chat.theater&&t.trim())){post("api/stop");want=null;return}if((chat.clips||[]).some(c=>c.working))return note("Still reading the recording…");if(!t.trim()&&!chat.attachments.length&&!(chat.clips||[]).length)return;
 if(aloud)unlock();stick=true;const r=await post("api/send",editing===null?{text:t}:{text:t,replace:editing});if(r.ok){$("input").value="";editing=null;note("");grow();if(touch)$("input").blur()}}

// ---- the sheet with this chat's options ---------------------------------------------------------------------------
function open(f){sheet=()=>{const y=$("sheet").scrollTop,a=document.activeElement;if(a&&a.tagName==="SELECT"&&$("sheet").contains(a))return;$("sheetbody").replaceChildren(...f().filter(Boolean));$("sheet").scrollTop=y};$("shade").hidden=$("sheet").hidden=false;sheet()}
function shut(){sheet=null;openH.clear();$("shade").hidden=$("sheet").hidden=true}
// an explanation sits under a (?): a tap opens it in place, another folds it
function ask(label){const b=el("button","q","?");b.type="button";b.setAttribute("aria-label","About "+label);b.setAttribute("aria-expanded",openH.has(label));b.onclick=e=>{e.preventDefault();e.stopPropagation();openH.has(label)?openH.delete(label):openH.add(label);if(sheet)sheet()};return b}
const says=(label,help)=>help&&openH.has(label)?el("small",null,help):null;
const opt=(label,help)=>el("span","l",el("span",null,label,help?ask(label):null),says(label,help));
const group=(...k)=>{k=k.filter(Boolean);return k.length?el("div","group",...k):null},head=t=>el("h2",null,t);
function pick(label,ic,items,value,fn){const s=el("select");s.setAttribute("aria-label",label);for(const x of items){const o=el("option",null,x.name);o.value=x.id;s.append(o)}s.value=value;s.onchange=()=>{s.blur();fn(s.value)};return el("div",null,icon(ic),opt(label),s)}
function toggle(label,ic,help,on,fn){const c=el("input","tog");c.type="checkbox";c.checked=on;c.setAttribute("aria-label",label);c.onchange=()=>fn(c.checked);return el("label",null,icon(ic),opt(label,help),c)}
function act(label,help,ic,fn,bad){const b=el("button","do"+(bad?" bad":""),icon(ic),el("span",null,label));b.type="button";b.onclick=()=>{shut();fn()};return help?el("div","has",b,ask(label),says(label,help)):b}
function choose(ic,items,value,fn){return group(...items.map(x=>{const on=x.id===value,b=el("button","do"+(on?" on":""),icon(ic),el("span",null,x.name),on?icon("check"):null);b.type="button";b.setAttribute("aria-pressed",on);b.onclick=()=>{shut();if(!on)fn(x.id)};return b}))}
// one of a few, side by side
function few(items,value,fn,ic){return el("div","seg",...items.map(x=>{const b=el("button",x.id===value?"on":null,ic?icon(ic[x.name]||"chat"):null,x.name);b.type="button";b.setAttribute("aria-pressed",x.id===value);b.onclick=()=>{if(x.id!==value)fn(x.id)};return b}))}
// the button in the message box: thinking first, then who answers
function modelSheet(){if(!chat)return[];const m=chat.models.length>1,mine=!chat.guest;
 if(chat.compose!=="chat")return pageOptions();
 const more=mine?group(chat.agents.length>1?pick("Agent","agent",chat.agents,chat.agent,v=>set({agent:v})):null,chat.can_speak&&chat.voices.length>1?pick("Voice","talk",chat.voices,chat.voice,v=>set({voice:v})):null):null;
 return[mine&&chat.thinking_options.length>1?head("Thinking"):null,mine&&chat.thinking_options.length>1?few(chat.thinking_options.map(o=>({id:o,name:o})),chat.thinking,v=>set({thinking:v})):null,more,m?head("Model"):null,m?choose("laptop",chat.models,chat.model,v=>set({model:v})):null]}
// on the Pictures and Speech pages: their own settings
function pageOptions(){const g=own&&own.groups.find(g=>g.icon===(chat.compose==="picture"?"pic":"speak"));if(!g)return[el("p","small",own?"There's nothing to set here.":"One moment…")];
 const voice=chat.compose==="speech"&&chat.voices.length>1?pick("Voice","talk",chat.voices,chat.voice,v=>set({voice:v})):null;return[head(g.name),group(voice,...g.items.slice(1).map(setting))]}
// the +: what goes with the message
function addSheet(){if(!chat)return[];
 return[group(act(chat.takes_sound||chat.takes_video?"Add files":"Add pictures",null,"clip",()=>chat.can_attach?$("file").click():note(chat.attach_tip||"This model can't read pictures."))),
  group(toggle("Web search","globe","The model can search, and read pages it finds or you link.",chat.search,v=>set({search:v})),chat.can_create?toggle("Create","pic","The model can make pictures and speech when you ask.",chat.create,v=>set({create:v})):null,
   chat.can_speak?toggle("Speak replies here","speak","Each reply is read aloud on this device.",aloud,speakHere):null,...chat.switches.map(s=>toggle(s.label,"chat",s.help,s.on,on=>set({switch:s.key,on}))))]}
// the ring: how full the chat is
function usageSheet(){if(!chat)return[];const line=(n,v)=>v?el("div","use",el("span",null,n),el("b",null,v)):null,full=chat.level||0,bar=el("div","meter"+(full>=.8?" hot":full>=.6?" warm":""),el("i"));bar.firstChild.style.width=Math.max(2.5,Math.min(1,full)*100)+"%";
 const about="What the model can keep in mind for this chat."+(chat.context_how?" "+chat.context_how+".":"")+" Compact frees up room: the model gets a short summary, and you can still read every message.";
 return[el("h2","big","Context",ask("Context")),says("Context",about),chat.context_max?bar:null,line("Used",chat.context_used+(chat.context_max?" ("+chat.context_text+")":" tokens")),line("Free",chat.context_left),line("Total",chat.context_max?chat.context_max+" tokens":""),
  chat.compose==="chat"&&!chat.guest?(()=>{const b=el("button","wide soft","Compact");b.type="button";b.disabled=chat.can_compact===false||chat.streaming||chat.compacting;b.onclick=()=>{shut();post("api/compact")};return b})():null]}

// ---- the drawer at the left: pages, chats, settings. It follows the finger ------------------------------------------
let own=null,isOwn=false,sideOn=false;const SEG={Chat:"chat",Pictures:"pic",Speech:"speak"};
// what only your own devices get: the saved chats, the settings, the agents
async function mine(ask){const r=await post("api/own",ask||{}),v=await r.json().catch(()=>null);if(v&&v.groups)own=v;const bad=(v&&v.error)||(r.ok?"":"The PC didn't answer.");
 if(path){$("seterr").hidden=!bad;$("seterr").textContent=bad}else if(bad)note(bad);if(sideOn)side();if(sheet)sheet();return!bad}
function side(){if(!chat)return;const temp=chat.mode==="Temporary",go=(label,ic,fn,bad)=>{const b=el("button","do"+(bad?" bad":""),icon(ic),el("span",null,label));b.type="button";b.onclick=fn;return b};
 $("sidetop").replaceChildren(...[chat.compose_options&&chat.compose_options.length>1&&!chat.guest?few(chat.compose_options.map(o=>({id:o.toLowerCase().replace(/s$/,""),name:o})),chat.compose,k=>{set({compose:k}).then(()=>mine())},SEG):null,
  chat.guest?(chat.rows.length?go("Start over","trash",()=>{slide(false);editing=null;note("");post("api/new")},true):null):go(temp?"Clear this chat":chat.compose==="picture"?"New set of pictures":chat.compose==="speech"?"New set of clips":"New chat",temp?"trash":"plus",()=>{slide(false);fresh()},temp)].filter(Boolean));
 const l=$("sidelist"),y=l.scrollTop;let rows=[];
 if(own&&own.list)rows=own.chats.map(c=>{const b=el("button","ch"+(c.current?" on":"")+(c.inside?" in":""),c.folder?icon("folder"):null,el("span",null,el("b",null,c.title||"New chat"),el("small",null,c.when)),c.folder?icon(c.open?"chev":"right"):null);b.type="button";b.onclick=async()=>{if(c.current)return slide(false);if(await mine({do:"open",id:c.id})&&!c.folder)slide(false)};return b});
 if(!rows.length&&isOwn&&own&&!temp)rows=[el("p","small",own.list?"No saved chats on this page yet.":"Your saved chats can show up here. Turn that on on the PC: Settings › Remote access › Saved chats on your phone.")];
 l.replaceChildren(...rows);l.scrollTop=y;
 $("sidefoot").replaceChildren(...[...(chat.apps||[]).filter(x=>safeUrl(x.url)).map(x=>{const a=el("a","do",icon("out"),el("span",null,x.name));a.href=safeUrl(x.url);a.target="_blank";a.rel="noopener noreferrer";return a}),
  isOwn?go("Settings","sliders",()=>{slide(false);enterSet("")}):chat.guest?go("Sign in as the owner","lock",()=>{slide(false);signing=true;showPair(asks)}):el("p","small","For settings and saved chats, use a device in your Tailscale account, or turn on a pairing code on the PC.")].filter(Boolean))}
function slide(on){const was=sideOn;sideOn=on;const s=$("side");s.style.transition=s.style.transform="";$("scrim").style.opacity="";document.body.classList.toggle("sided",on);s.inert=!on;if(on&&!was){$("input").blur();side();if(isOwn)mine()}}
$("scrim").onclick=()=>slide(false);
{let t=null;const w=()=>$("side").offsetWidth;
 // (not where something else moves sideways, or is being read closely)
 const taken=e=>{for(let n=e;n&&n!==document.body;n=n.parentElement){if(n.id==="view"||n.id==="sheet"||n.id==="pair"||n.tagName==="TEXTAREA"||n.tagName==="INPUT")return true;if(n.scrollWidth>n.clientWidth+4&&/auto|scroll/.test(getComputedStyle(n).overflowX))return true}return false};
 addEventListener("touchstart",e=>{t=e.touches.length===1&&chat&&!sheet&&!view&&!taken(e.target)&&!String(getSelection())?{x:e.touches[0].clientX,y:e.touches[0].clientY,at:e.timeStamp,go:false,set:!!path}:null},{passive:true});
 addEventListener("touchmove",e=>{if(!t)return;const dx=e.touches[0].clientX-t.x,dy=e.touches[0].clientY-t.y;
  if(!t.go){if(Math.abs(dy)>12&&Math.abs(dy)>Math.abs(dx)){t=null;return}if(Math.abs(dx)<12||Math.abs(dx)<1.4*Math.abs(dy))return;if(t.set?dx<0:sideOn?dx>0:dx<0){t=null;return}t.go=true;t.x+=dx>0?12:-12;if(!t.set&&!sideOn){$("input").blur();side()}}
  if(e.cancelable)e.preventDefault();t.dx=e.touches[0].clientX-t.x;if(t.set)return;
  const p=Math.max(0,Math.min(1,(sideOn?1:0)+t.dx/w()));t.p=p;$("side").style.transition="none";$("side").style.transform="translateX("+(p-1)*100+"%)";$("scrim").style.opacity=p},{passive:false});
 const end=e=>{if(t&&t.go){const quick=Math.abs(t.dx)>30&&e.timeStamp-t.at<300;if(t.set){if(t.dx>70||quick)history.back()}else slide(quick?t.dx>0:t.p>.5)}t=null};
 addEventListener("touchend",end);addEventListener("touchcancel",end)}

// ---- settings: a page for each part, for your own devices ------------------------------------------------------------
let path=null;
function enterSet(p){path=path||[];path.push(p);history.pushState({set:1},"");$("seterr").hidden=true;drawSet();if(p==="")mine().then(()=>path&&drawSet())}
function leave(){path=null;$("set").hidden=true}
function setting(x){const go=v=>mine({do:"set",key:x.key,value:v}).then(()=>{if(path)drawSet()});
 if(x.kind==="switch"){const i=el("input","tog");i.type="checkbox";i.checked=x.value;i.setAttribute("aria-label",x.name);i.onchange=()=>go(i.checked);return el("label",null,el("span","l",x.name,x.note?el("small",null,x.note):null),i)}
 if(x.kind==="choice"){const s=el("select");s.setAttribute("aria-label",x.name);for(const o of x.options){const e=el("option",null,o.name);e.value=o.id;s.append(e)}s.value=x.value;s.onchange=()=>{s.blur();go(s.value)};return el("div",null,el("span","l",x.name),s)}
 const i=el("input","num");i.inputMode="decimal";i.placeholder=x.hint;i.value=x.value;i.setAttribute("aria-label",x.name);i.onchange=()=>go(i.value);i.onkeydown=e=>{if(e.key==="Enter")i.blur()};return el("label",null,el("span","l",x.name),i)}
function drawSet(){if(!path)return;const p=path[path.length-1],b=$("setbody");$("set").hidden=false;let name="Settings",k=[];
 const row=(label,ic,to,note)=>{const e=el("button","do",icon(ic),el("span","l",label,note?el("small",null,note):null),icon("right"));e.type="button";e.onclick=()=>enterSet(to);return e};
 if(!own)k=[el("p","small","One moment…")];
 else if(p==="")k=[group(row("Agents","agent","agents")),group(...own.groups.map(g=>row(g.name,g.icon,"g"+g.icon))),el("p","small","Remote access, protection, code and plugins are set on the PC.")];
 else if(p==="agents"){name="Agents";k=[group(...own.agents.map(g=>row(g.name,"agent","a"+g.id,g.default?"Every chat without an agent":g.sub?"Subagent":"")),row("New agent","plus","a")),el("p","small","Encrypted agents stay on the PC.")]}
 else if(p[0]==="g"){const g=own.groups.find(g=>"g"+g.icon===p);if(g){name=g.name;k=[group(...g.items.map(setting)),g.note?el("p","small",g.note):null]}}
 else{const g=own.agents.find(g=>"a"+g.id===p)||{id:"",name:"",instructions:"",model:"",thinking:""};name=g.id?g.name:"New agent";
  const field=(label,e)=>el("label","field",el("span",null,label),e),n=el("input");n.value=g.name;n.maxLength=60;const t=el("textarea");t.rows=9;t.value=g.instructions;t.placeholder="Its role, its tone, what to do and avoid…";
  const sel=(items,v)=>{const s=el("select");for(const o of items){const e=el("option",null,o.name);e.value=o.id;s.append(e)}s.value=v;return s},m=sel([{id:"",name:"The chat's model"},...own.models.filter(x=>x.id)],g.model),h=sel([{id:"",name:"As the chat has it"},...chat.thinking_options.map(o=>({id:o,name:o}))],g.thinking);
  const save=el("button","wide main","Save");save.type="button";save.onclick=async()=>{save.disabled=true;if(await mine({do:"agent",id:g.id,name:n.value,instructions:t.value,model:m.value,thinking:h.value}))history.back();save.disabled=false};
  const gone=el("button","wide plain bad","Delete");gone.type="button";gone.onclick=async()=>{if(confirm("Delete “"+g.name+"”? It can't be brought back.")&&await mine({do:"agent-gone",id:g.id}))history.back()};
  k=[g.default?null:field("Name",n),field("Instructions",t),g.default?null:group(el("div",null,el("span","l","Model"),m),el("div",null,el("span","l","Thinking"),h)),save,g.id&&!g.default?gone:null]}
 $("set").querySelector("h1").textContent=name;b.replaceChildren(...k.filter(Boolean));b.scrollTop=0}
$("setback").onclick=()=>history.back();

function fresh(){if(!chat)return;if(chat.mode==="Temporary"&&!confirm("Wipe this chat? It can't be brought back."))return;editing=null;note("");post("api/new")}

{const s=$("sheet");let y=null;s.addEventListener("touchstart",e=>{y=s.scrollTop<=0&&e.touches.length===1&&e.target.tagName!=="SELECT"?e.touches[0].clientY:null},{passive:true});
 s.addEventListener("touchmove",e=>{if(y===null)return;const d=e.touches[0].clientY-y;if(d<=0){if(!s.style.transform)y=null;return}if(e.cancelable)e.preventDefault();s.style.transform="translateY("+d+"px)"},{passive:false});
 const end=e=>{if(y===null)return;const d=e.changedTouches[0].clientY-y;y=null;s.style.transform="";if(d>90)shut()};s.addEventListener("touchend",end);s.addEventListener("touchcancel",end)}

// ---- a picture, large --------------------------------------------------------------------------------------------
function look(id,alt){view={s:1,x:0,y:0,p:new Map()};const v=$("view"),i=v.querySelector("img");i.src=img(id);i.alt=alt;v.querySelector("a").href=img(id);v.querySelector("a").download="picture";v.querySelector("span").textContent=touch?"Pinch or double-tap to zoom":"Scroll to zoom";place();v.hidden=false;history.pushState({view:1},"")}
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
$("viewclose").onclick=()=>history.back();addEventListener("popstate",()=>{if(view)unlook();else if(path){path.pop();if(path.length)drawSet();else leave()}});

// ---- dictation: recorded here, written down on the PC, never kept --------------------------------------------------
async function mic(){if(rec){rec.stop();return}
 if(!navigator.mediaDevices){note("The microphone needs QwkChat's https address (on the PC: Settings › Remote access).");return}
 let s;try{s=await navigator.mediaDevices.getUserMedia({audio:{echoCancellation:true,noiseSuppression:true,channelCount:1}})}catch(e){note("The microphone wasn't allowed.");return}
 const parts=[],m=new MediaRecorder(s);rec=m;m.ondataavailable=e=>parts.push(e.data);const t=setTimeout(()=>m.state!=="inactive"&&m.stop(),120000);
 m.onstop=async()=>{clearTimeout(t);s.getTracks().forEach(x=>x.stop());rec=null;$("mic").className="icon";$("mic").disabled=true;$("status").textContent="Writing it down…";
  try{const wav=await toWav(new Blob(parts,{type:m.mimeType}));if(chat&&chat.hears_itself){const r=await post("api/attach",wav,"audio/wav");if(!r.ok)note("It couldn't be added.");$("mic").disabled=false;if(chat)render();return}const r=await post("api/hear",wav,"audio/wav"),j=await r.json().catch(()=>({}));if(!r.ok)note(j.error||"It couldn't be written down.");else if(j.text){const i=$("input");i.value=(i.value.trim()?i.value.trimEnd()+" ":"")+j.text;grow()}else note("Nothing was understood.")}catch(e){note("It couldn't be written down.")}
  $("mic").disabled=false;if(chat)render()};
 m.start();$("mic").className="icon rec";render()}
async function toWav(blob){const A=new(window.AudioContext||window.webkitAudioContext)(),b=await A.decodeAudioData(await blob.arrayBuffer());A.close();const n=Math.ceil(b.duration*16000),o=new OfflineAudioContext(1,n,16000),q=o.createBufferSource();q.buffer=b;q.connect(o.destination);q.start();const f=(await o.startRendering()).getChannelData(0),d=new DataView(new ArrayBuffer(44+n*2)),w=(p,t)=>[...t].forEach((c,i)=>d.setUint8(p+i,c.charCodeAt(0)));
 w(0,"RIFF");d.setUint32(4,36+n*2,true);w(8,"WAVEfmt ");d.setUint32(16,16,true);d.setUint16(20,1,true);d.setUint16(22,1,true);d.setUint32(24,16000,true);d.setUint32(28,32000,true);d.setUint16(32,2,true);d.setUint16(34,16,true);w(36,"data");d.setUint32(40,n*2,true);f.forEach((x,i)=>d.setInt16(44+i*2,Math.max(-1,Math.min(1,x))*32767,true));return d.buffer}

// ---- pairing, and the poll ----------------------------------------------------------------------------------------
// what the PC wants from this device: a code, the password, or nothing (guest mode, or the code is off)
let asks={code:true},signing=false,full=false;
function pairView(){const a=asks,both=a.code!==false&&a.password,only=a.code===false;$("pair").hidden=false;$("app").hidden=true;
 $("pair").querySelector("h1").textContent=a.guest?"Sign in":"Pair this device";
 $("pairtext").textContent=only?(a.password?"Type the password of your saved chats.":"Signing in is off on the PC."):both?"Type the code from your PC, or the password of your saved chats.":"Type the code QwkChat shows on your PC.";
 $("pairhelp").querySelector("p").textContent=only&&!a.password?"The PC has no pairing code or password set. (A password only works over Tailscale or https.)":"On the PC: Settings › Remote access. If you set a code of your own, use that one.";$("pairhelp").hidden=only&&!!a.password;$("pairhelp").querySelector("summary").lastChild.textContent=only?"Why?":"Where is the code?";
 const c=$("code");c.inputMode=a.password?"text":"numeric";c.maxLength=a.password?200:16;c.type=a.password?"password":"text";c.placeholder=only?"Password":both?"Code or password":"123 456";c.autocomplete=a.password?"off":"one-time-code";$("pairform").hidden=only&&!a.password;$("asguest").hidden=!a.guest}
function showPair(a){if(a&&a.pair)asks=a;if($("pair").hidden){shut();slide(false);if(path)leave();own=null;isOwn=false;chat=null;shown=[];version=0;$("rows").replaceChildren();pairView();$("code").focus()}else pairView()}
async function enter(){// straight in, when nothing is asked
 const o={method:"POST",headers:{"X-QC":"1","Content-Type":"application/json"},credentials:"same-origin",body:"{}"};
 if(asks.open){const r=await fetch("api/pair",o);return r.ok}
 if(asks.guest&&!signing){const r=await fetch("api/guest",o);if(r.ok){full=false;return true}const j=await r.json().catch(()=>({}));full=true;$("pairerr").textContent=j.error||"Guests aren't let in right now."}return false}
$("asguest").onclick=async()=>{signing=false;$("pairerr").textContent="";version=0;if(chat){pairOff();return}if(await enter())version=0};
const pairOff=()=>{$("pair").hidden=true;$("app").hidden=false;render()};
$("pairform").onsubmit=async e=>{e.preventDefault();const t=$("code").value.trim(),code=asks.code!==false&&(!asks.password||/^[\d\s]{1,16}$/.test(t));
 const go=b=>fetch("api/pair",{method:"POST",headers:{"X-QC":"1","Content-Type":"application/json"},credentials:"same-origin",body:JSON.stringify(b)});
 let r;try{r=await go(code?{code:t}:{password:$("code").value})}catch(_){$("pairerr").textContent="Can't reach the PC.";return}
 if(r.ok){signing=false;full=false;$("pairerr").textContent="";$("code").value="";$("code").blur();version=0;chat=null;$("pair").hidden=true}else{const j=await r.json().catch(()=>({}));$("pairerr").textContent=j.error||"Couldn't pair."}};
async function poll(){for(;;){try{const r=await fetch("api/state?since="+version,{credentials:"same-origin"});
 if(r.status===401){asks=await r.json().catch(()=>asks);if(await enter()){version=0;continue}showPair(asks);await new Promise(f=>setTimeout(f,full?5000:1200));continue}if(!r.ok)throw 0;
 const j=await r.json();if(signing&&j.chat&&j.chat.guest){version=j.version;chat=j.chat;continue}$("pair").hidden=true;$("app").hidden=false;isOwn=!!j.own;if(j.version===version&&chat)continue;version=j.version;if(!j.chat||!chat||j.chat.chat_id!==chat.chat_id){openT.clear();editing=null;want=null;stick=true;if(playing){snd.pause();playing=null}if(sideOn&&isOwn&&own)setTimeout(mine,300)}chat=j.chat;render();auto()}
 catch(e){$("status").textContent="Can't reach the PC. Trying again…";$("status").className="";await new Promise(f=>setTimeout(f,2500))}}}

$("send").replaceChildren(icon("up"));$("add").replaceChildren(icon("plus"));$("setback").replaceChildren(icon("back"));$("side").inert=true;$("mic").replaceChildren(icon("mic"));$("down").replaceChildren(icon("down"));
$("menu").replaceChildren(icon("menu"));$("menu").onclick=()=>chat&&slide(true);$("pill").onclick=()=>{if(!chat)return;open(modelSheet);if(chat.compose!=="chat")mine()};$("ring").onclick=()=>chat&&open(usageSheet);$("shade").onclick=shut;$("new").onclick=fresh;$("mic").onclick=mic;$("send").onclick=send;
$("note").lastElementChild.onclick=()=>{if(editing!==null){editing=null;$("input").value="";grow()}note("")};
$("down").onclick=()=>{stick=true;$("log").scrollTo({top:$("log").scrollHeight,behavior:"smooth"})};
$("log").addEventListener("scroll",()=>{const l=$("log"),far=l.scrollHeight-l.scrollTop-l.clientHeight;stick=far<70;$("down").hidden=far<260},{passive:true});
$("input").oninput=grow;$("input").addEventListener("keydown",e=>{if(e.key==="Enter"&&!e.shiftKey&&!touch&&!e.isComposing){e.preventDefault();send()}});
$("input").addEventListener("paste",e=>{const f=[...e.clipboardData.files].filter(x=>x.type.startsWith("image/"));if(f.length){e.preventDefault();add(f)}});
$("add").onclick=()=>chat&&(chat.compose==="chat"?open(addSheet):$("file").click());
async function add(files){for(const f of files){const big=/^(audio|video)\//.test(f.type);if(f.size>(big?150:30)*1048576){note("That file is too large to send from here (at most "+(big?150:30)+" MB). Attach it on the PC.");continue}if(big)note("Sending “"+f.name+"”…");const r=await post("api/attach",f,f.type||"application/octet-stream",f.name);if(big&&r.ok)note("")}}
$("file").onchange=async()=>{await add([...$("file").files]);$("file").value=""};
addEventListener("keydown",e=>{if(e.key==="Escape"){if(view||(path&&!sheet))history.back();else if(sheet)shut();else slide(false)}});
document.addEventListener("click",e=>{const a=e.target.closest("a[target=_blank]");if(a&&!confirm("Open this link?\n"+a.href))e.preventDefault()});
// the keyboard on an iPhone covers the page instead of making it smaller: follow the part that's seen
if(window.visualViewport){const f=()=>{document.documentElement.style.setProperty("--h",visualViewport.height+"px");scrollTo(0,0);if(stick)bottom()};visualViewport.addEventListener("resize",f);f()}
new ResizeObserver(foot).observe(document.querySelector("footer"));poll();
