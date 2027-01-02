import{B as R0}from"./chunk-0wf7h4r9.js";import{D as O0}from"./chunk-1sxwpnpt.js";import{E as L0}from"./chunk-ammqc663.js";import"./chunk-7gmmcg0z.js";import"./chunk-h4vhhwb0.js";import"./chunk-hh64x4fe.js";import"./chunk-6c9d1kam.js";import"./chunk-snkawnmp.js";import"./chunk-8c0ycgms.js";import"./chunk-g6t7q9at.js";import"./chunk-b65x1c29.js";import"./chunk-z6tv917f.js";import"./chunk-h4nsgdrq.js";import"./chunk-2yc4n0pf.js";import"./chunk-sj05rx6b.js";import"./chunk-tdzq9xch.js";import"./chunk-cackha18.js";import"./chunk-bamts59j.js";import"./chunk-0n3nsbmn.js";import{_c as d}from"./chunk-ss0yv0z8.js";import"./chunk-ybgv8pkr.js";import{$d as X0,Gd as s,Ud as J0,Zd as V0,_d as F0,ae as B0,be as P0,ce as U0,de as I0,td as i,vd as Q0}from"./chunk-pj97qdeb.js";import{me as l}from"./chunk-1bcx34bp.js";import{lf as Q}from"./chunk-a5dj264s.js";import"./chunk-hfs3xrkp.js";var H0=Q(()=>({domains:new Map,transitions:[]}),"createDefaultData"),u=H0(),C0=Q(()=>u.domains,"getDomains"),D0=Q(()=>u.transitions,"getTransitions"),N0=Q(($)=>{if(!$)return;for(let q of $){let z=q.domain,Z=(q.items??[]).map((F)=>({label:F.label}));u.domains.set(z,{name:z,items:Z})}},"setDomains"),w0=Q(($)=>{if(!$)return;u.transitions=$.filter((q)=>{if(q.from===q.to)return l.warn(`Cynefin: self-loop transition on domain "${q.from}" is not meaningful and will be skipped.`),!1;return!0}).map((q)=>({from:q.from,to:q.to,label:q.label||void 0}))},"setTransitions"),_0=Q(()=>{return d({...Q0.cynefin,...s().cynefin})},"getConfig"),b0=Q(()=>{V0(),u=H0()},"clear"),h={getDomains:C0,getTransitions:D0,setDomains:N0,setTransitions:w0,getConfig:_0,clear:b0,setAccTitle:F0,getAccTitle:X0,setDiagramTitle:U0,getDiagramTitle:I0,getAccDescription:P0,setAccDescription:B0},x0=Q(($)=>{R0($,h),h.setDomains($.domains),h.setTransitions($.transitions)},"populate"),f0={parse:Q(async($)=>{let q=await L0("cynefin",$);l.debug(q),x0(q)},"parse")};function g($){let q=$+1831565813|0;return q=Math.imul(q^q>>>15,q|1),q^=q+Math.imul(q^q>>>7,q|61),((q^q>>>14)>>>0)/4294967296}Q(g,"seededRandom");function E0($){let q=0;for(let z=0;z<$.length;z++){let Z=$.charCodeAt(z);q=(q<<5)-q+Z,q|=0}return q}Q(E0,"hashString");function M0($,q){if(typeof $==="number"&&Number.isFinite($)&&$!==0)return $;return E0(q)}Q(M0,"resolveSeed");function W0($,q,z,Z){let F=$/2,U=Z??$*0.015,r=7,x=q/7,B=[];for(let K=0;K<=7;K++){let I=g(z+K*17)*U*2-U;B.push({x:F+I,y:K*x})}let A=`M${B[0].x},${B[0].y}`;for(let K=0;K<B.length-1;K++){let I=B[K],V=B[K+1],P=(I.y+V.y)/2,W=K%2===0?1:-1,L=U*1.5*W*g(z+K*31+7),f=I.x+L,y=P,p=V.x-L;A+=` C${f},${y} ${p},${P} ${V.x},${V.y}`}return A}Q(W0,"generateFoldPath");function v0($,q,z,Z){let F=q/2,U=Z??q*0.015,r=7,x=$/7,B=[];for(let K=0;K<=7;K++){let I=g(z+K*23)*U*2-U;B.push({x:K*x,y:F+I})}let A=`M${B[0].x},${B[0].y}`;for(let K=0;K<B.length-1;K++){let I=B[K],V=B[K+1],P=(I.x+V.x)/2,W=K%2===0?1:-1,L=U*1.5*W*g(z+K*37+11),f=P,y=I.y+L,p=P,D=V.y-L;A+=` C${f},${y} ${p},${D} ${V.x},${V.y}`}return A}Q(v0,"generateHorizontalBoundary");function G0($,q){let z=$/2,Z=q*0.5,F=q,U=$*0.03;return[`M${z},${Z}`,`C${z+U},${Z+(F-Z)*0.2}`,`${z-U*1.5},${Z+(F-Z)*0.55}`,`${z+U*0.5},${Z+(F-Z)*0.75}`,`C${z-U},${Z+(F-Z)*0.85}`,`${z+U*0.3},${Z+(F-Z)*0.95}`,`${z},${F}`].join(" ")}Q(G0,"generateCliffPath");function A0($,q,z,Z){return[`M${$-z},${q}`,`A${z},${Z} 0 1,1 ${$+z},${q}`,`A${z},${Z} 0 1,1 ${$-z},${q}`,"Z"].join(" ")}Q(A0,"generateConfusionPath");var K0={complex:{model:"Probe → Sense → Respond",practice:"Emergent Practices"},complicated:{model:"Sense → Analyse → Respond",practice:"Good Practices"},clear:{model:"Sense → Categorise → Respond",practice:"Best Practices"},chaotic:{model:"Act → Sense → Respond",practice:"Novel Practices"},confusion:{model:"",practice:"Disorder"}},y0=Q(($,q)=>{let z=$/2,Z=q/2;return{complex:{cx:z/2,cy:Z/2,x:0,y:0,w:z,h:Z},complicated:{cx:z+z/2,cy:Z/2,x:z,y:0,w:z,h:Z},chaotic:{cx:z/2,cy:Z+Z/2,x:0,y:Z,w:z,h:Z},clear:{cx:z+z/2,cy:Z+Z/2,x:z,y:Z,w:z,h:Z},confusion:{cx:z,cy:Z,x:z*0.7,y:Z*0.7,w:z*0.6,h:Z*0.6}}},"getDomainLayouts"),p0=Q(()=>{let $=i(),q=s();return d($,q.themeVariables).cynefin},"getCynefinDomainColors"),o=3,c0=Q(($,q,z,Z)=>{let F=Z.db,U=F.getDomains(),r=F.getTransitions(),x=F.getDiagramTitle(),B=F.getAccTitle(),A=F.getAccDescription(),K=F.getConfig(),I=p0();l.debug("Rendering Cynefin diagram");let{width:V,height:P,padding:W,showDomainDescriptions:L,boundaryAmplitude:f}=K,y=V+W*2,p=P+W*2,D={complex:I.complexBg,complicated:I.complicatedBg,clear:I.clearBg,chaotic:I.chaoticBg,confusion:I.confusionBg},j=O0(q);if(J0(j,p,y,K.useMaxWidth??!0),j.attr("viewBox",`0 0 ${y} ${p}`),B)j.append("title").text(B);if(A)j.append("desc").text(A);let S=j.append("g").attr("transform",`translate(${W}, ${W})`),c=y0(V,P),e=M0(K.seed,q),j0=S.append("g").attr("class","cynefin-backgrounds"),n=["complex","complicated","chaotic","clear"];for(let X of n){let J=c[X];j0.append("rect").attr("class","cynefinDomain").attr("x",J.x).attr("y",J.y).attr("width",J.w).attr("height",J.h).attr("fill",D[X]).attr("fill-opacity",0.4).attr("stroke","none")}let a=S.append("g").attr("class","cynefin-boundaries");a.append("path").attr("class","cynefinBoundary").attr("d",W0(V,P,e,f)).attr("fill","none"),a.append("path").attr("class","cynefinBoundary").attr("d",v0(V,P,e+100,f)).attr("fill","none"),a.append("path").attr("class","cynefinCliff").attr("d",G0(V,P)).attr("fill","none");let S0=V*0.15,T0=P*0.15;S.append("path").attr("class","cynefinConfusion").attr("d",A0(V/2,P/2,S0,T0)).attr("fill",D.confusion).attr("fill-opacity",0.5);let t=S.append("g").attr("class","cynefin-labels");for(let X of n){let J=c[X];t.append("text").attr("class","cynefinDomainLabel").attr("x",J.cx).attr("y",L?J.cy-30:J.cy).attr("text-anchor","middle").attr("dominant-baseline","middle").text(X.charAt(0).toUpperCase()+X.slice(1))}if(t.append("text").attr("class","cynefinDomainLabel").attr("x",V/2).attr("y",L?P/2-10:P/2).attr("text-anchor","middle").attr("dominant-baseline","middle").text("Confusion"),L){let X=S.append("g").attr("class","cynefin-subtitles");for(let J of n){let R=c[J],O=K0[J];X.append("text").attr("class","cynefinSubtitle").attr("x",R.cx).attr("y",R.cy-10).attr("text-anchor","middle").attr("dominant-baseline","middle").text(O.model),X.append("text").attr("class","cynefinSubtitle").attr("x",R.cx).attr("y",R.cy+5).attr("text-anchor","middle").attr("dominant-baseline","middle").text(O.practice)}X.append("text").attr("class","cynefinSubtitle").attr("x",V/2).attr("y",P/2+8).attr("text-anchor","middle").attr("dominant-baseline","middle").text(K0.confusion.practice)}let $0=S.append("g").attr("class","cynefin-items"),T=26,q0=10,k0=["complex","complicated","chaotic","clear","confusion"];for(let X of k0){let J=U.get(X);if(!J||J.items.length===0)continue;let R=c[X],O=X==="confusion",N=J.items,w=0;if(O&&J.items.length>o)w=J.items.length-o,N=J.items.slice(0,o);let k;if(O){let E=L?22:14;k=R.cy+E}else k=R.cy+(L?25:15);if([...N].forEach((E,Y)=>{let v=k+Y*(T+4),C=$0.append("g"),_=C.append("text").attr("class","cynefinItemText").attr("x",0).attr("y",T/2).attr("text-anchor","middle").attr("dominant-baseline","central").text(E.label),M=E.label.length*7,H=_.node();if(H&&typeof H.getBBox==="function"){let m=H.getBBox();if(m.width>0)M=m.width}let G=M+q0*2,b=R.cx-G/2;C.attr("transform",`translate(${b}, ${v})`),C.insert("rect","text").attr("class","cynefinItem").attr("x",0).attr("y",0).attr("width",G).attr("height",T).attr("rx",4).attr("ry",4).attr("fill",D[X]).attr("fill-opacity",0.95),_.attr("x",G/2).attr("y",T/2)}),w>0){let E=k+N.length*(T+4),Y=`+${w} more`,v=$0.append("g"),C=v.append("text").attr("class","cynefinItemText").attr("x",0).attr("y",T/2).attr("text-anchor","middle").attr("dominant-baseline","central").text(Y),_=Y.length*7,M=C.node();if(M&&typeof M.getBBox==="function"){let b=M.getBBox();if(b.width>0)_=b.width}let H=_+q0*2,G=R.cx-H/2;v.attr("transform",`translate(${G}, ${E})`),v.insert("rect","text").attr("class","cynefinItemOverflow").attr("x",0).attr("y",0).attr("width",H).attr("height",T).attr("rx",4).attr("ry",4).attr("fill",D[X]).attr("fill-opacity",0.6),C.attr("x",H/2).attr("y",T/2)}}if(r.length>0){let X=j.select("defs").empty()?j.append("defs"):j.select("defs"),J=`cynefin-arrow-${q}`;X.append("marker").attr("id",J).attr("viewBox","0 0 10 10").attr("refX",9).attr("refY",5).attr("markerWidth",6).attr("markerHeight",6).attr("orient","auto-start-reverse").append("path").attr("d","M 0 0 L 10 5 L 0 10 z").attr("class","cynefinArrowHead");let R=S.append("g").attr("class","cynefin-arrows");r.forEach((O)=>{let N=c[O.from],w=c[O.to];if(!N||!w)return;if(O.from===O.to){l.warn(`Cynefin renderer: skipping self-loop on domain "${O.from}"`);return}let{cx:k,cy:E}=N,Y=w.cx,v=w.cy,C=(k+Y)/2,_=(E+v)/2,M=Y-k,H=v-E,G=Math.sqrt(M*M+H*H),b=G*0.15,m=-H/G,Y0=M/G,z0=C+m*b,Z0=_+Y0*b;if(R.append("path").attr("class","cynefinArrowLine").attr("d",`M${k},${E} Q${z0},${Z0} ${Y},${v}`).attr("fill","none").attr("marker-end",`url(#${J})`),O.label)R.append("text").attr("class","cynefinArrowLabel").attr("x",z0).attr("y",Z0-6).attr("text-anchor","middle").attr("dominant-baseline","auto").text(O.label)})}if(x)S.append("text").attr("class","cynefinTitle").attr("x",V/2).attr("y",-W/2).attr("text-anchor","middle").attr("dominant-baseline","middle").text(x)},"draw"),l0={draw:c0},g0=Q(()=>{let $=i(),q=s();return d($,q.themeVariables).cynefin},"getCynefinTheme"),u0=Q(()=>{let $=g0();return`
	.cynefinDomain {
		stroke: none;
	}
	.cynefinDomainLabel {
		font-size: ${$.domainFontSize}px;
		font-weight: bold;
		fill: ${$.labelColor};
	}
	.cynefinSubtitle {
		font-size: ${$.itemFontSize-1}px;
		fill: ${$.textColor};
		font-style: italic;
	}
	.cynefinItem {
		fill-opacity: 0.95;
		stroke: ${$.boundaryColor};
		stroke-width: 1;
	}
	.cynefinItemText {
		font-size: ${$.itemFontSize}px;
		fill: ${$.textColor};
	}
	.cynefinItemOverflow {
		fill-opacity: 0.6;
		stroke: ${$.boundaryColor};
		stroke-width: 1;
		stroke-dasharray: 3 2;
	}
	.cynefinBoundary {
		stroke: ${$.boundaryColor};
		stroke-width: ${$.boundaryWidth};
		stroke-dasharray: 6 3;
	}
	.cynefinCliff {
		stroke: ${$.cliffColor};
		stroke-width: ${$.cliffWidth};
	}
	.cynefinConfusion {
		stroke: ${$.boundaryColor};
		stroke-width: 1.5;
		stroke-dasharray: 4 2;
	}
	.cynefinArrowLine {
		stroke: ${$.arrowColor};
		stroke-width: ${$.arrowWidth};
		fill: none;
	}
	.cynefinArrowHead {
		fill: ${$.arrowColor};
		stroke: none;
	}
	.cynefinArrowLabel {
		font-size: ${$.itemFontSize-1}px;
		fill: ${$.textColor};
	}
	.cynefinTitle {
		font-size: ${$.domainFontSize+2}px;
		font-weight: bold;
		fill: ${$.labelColor};
	}
	`},"styles"),r0=u0,O9={parser:f0,db:h,renderer:l0,styles:r0};export{O9 as diagram};
