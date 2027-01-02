import{B as v}from"./chunk-0wf7h4r9.js";import{D as h}from"./chunk-1sxwpnpt.js";import{E as _}from"./chunk-ammqc663.js";import"./chunk-7gmmcg0z.js";import"./chunk-h4vhhwb0.js";import"./chunk-hh64x4fe.js";import"./chunk-6c9d1kam.js";import"./chunk-snkawnmp.js";import"./chunk-8c0ycgms.js";import"./chunk-g6t7q9at.js";import"./chunk-b65x1c29.js";import"./chunk-z6tv917f.js";import"./chunk-h4nsgdrq.js";import"./chunk-2yc4n0pf.js";import"./chunk-sj05rx6b.js";import"./chunk-tdzq9xch.js";import"./chunk-cackha18.js";import"./chunk-bamts59j.js";import"./chunk-0n3nsbmn.js";import{_c as G}from"./chunk-ss0yv0z8.js";import"./chunk-ybgv8pkr.js";import{$d as C,Gd as R,Ud as T,Zd as b,_d as j,ae as O,be as V,ce as k,de as A,td as M,vd as S}from"./chunk-pj97qdeb.js";import{me as D}from"./chunk-1bcx34bp.js";import{lf as X}from"./chunk-a5dj264s.js";import"./chunk-hfs3xrkp.js";var I={showLegend:!0,ticks:5,max:null,min:0,graticule:"circle"},y=32,x={axes:[],curves:[],options:I},W=structuredClone(x),c=S.radar,r=X(()=>{return G({...c,...R().radar})},"getConfig"),f=X(()=>W.axes,"getAxes"),o=X(()=>W.curves,"getCurves"),t=X(()=>W.options,"getOptions"),s=X((z)=>{W.axes=z.map((q)=>{return{name:q.name,label:q.label??q.name}})},"setAxes"),a=X((z)=>{W.curves=z.map((q)=>{return{name:q.name,label:q.label??q.name,entries:n(q.entries)}})},"setCurves"),n=X((z)=>{if(z[0].axis==null)return z.map(($)=>$.value);let q=f();if(q.length===0)throw Error("Axes must be populated before curves for reference entries");return q.map(($)=>{let Z=z.find((Q)=>Q.axis?.$refText===$.name);if(Z===void 0)throw Error("Missing entry for axis "+$.label);return Z.value})},"computeCurveEntries"),i=X((z)=>{let q=z.reduce(($,Z)=>{return $[Z.name]=Z,$},{});if(W.options={showLegend:q.showLegend?.value??I.showLegend,ticks:q.ticks?.value??I.ticks,max:q.max?.value??I.max,min:q.min?.value??I.min,graticule:q.graticule?.value??I.graticule},W.options.ticks>y)D.warn(`Radar diagram ticks (${W.options.ticks}) exceeds maximum allowed (${y}). Using ${y} instead.`),W.options.ticks=y},"setOptions"),e=X(()=>{b(),W=structuredClone(x)},"clear"),P={getAxes:f,getCurves:o,getOptions:t,setAxes:s,setCurves:a,setOptions:i,getConfig:r,clear:e,setAccTitle:j,getAccTitle:C,setDiagramTitle:k,getDiagramTitle:A,getAccDescription:V,setAccDescription:O},qq=X((z)=>{v(z,P);let{axes:q,curves:$,options:Z}=z;P.setAxes(q),P.setCurves($),P.setOptions(Z)},"populate"),$q={parse:X(async(z)=>{let q=await _("radar",z);D.debug(q),qq(q)},"parse")},zq=X((z,q,$,Z)=>{let Q=Z.db,F=Q.getAxes(),H=Q.getCurves(),B=Q.getOptions(),J=Q.getConfig(),K=Q.getDiagramTitle(),w=h(q),Y=Zq(w,J),N=B.max??Math.max(...H.map((U)=>Math.max(...U.entries))),E=B.min,L=Math.min(J.width,J.height)/2;Qq(Y,F,L,B.ticks,B.graticule),Bq(Y,F,L,J),m(Y,F,H,E,N,B.graticule,J),d(Y,H,B.showLegend,J),Y.append("text").attr("class","radarTitle").text(K).attr("x",0).attr("y",-J.height/2-J.marginTop)},"draw"),Zq=X((z,q)=>{let $=q.width+q.marginLeft+q.marginRight,Z=q.height+q.marginTop+q.marginBottom,Q={x:q.marginLeft+q.width/2,y:q.marginTop+q.height/2};return T(z,Z,$,q.useMaxWidth??!0),z.attr("viewBox",`0 0 ${$} ${Z}`).attr("overflow","visible"),z.append("g").attr("transform",`translate(${Q.x}, ${Q.y})`)},"drawFrame"),Qq=X((z,q,$,Z,Q)=>{if(Q==="circle")for(let F=0;F<Z;F++){let H=$*(F+1)/Z;z.append("circle").attr("r",H).attr("class","radarGraticule")}else if(Q==="polygon"){let F=q.length;for(let H=0;H<Z;H++){let B=$*(H+1)/Z,J=q.map((K,w)=>{let Y=2*w*Math.PI/F-Math.PI/2,N=B*Math.cos(Y),E=B*Math.sin(Y);return`${N},${E}`}).join(" ");z.append("polygon").attr("points",J).attr("class","radarGraticule")}}},"drawGraticule"),Bq=X((z,q,$,Z)=>{let Q=q.length;for(let F=0;F<Q;F++){let H=q[F].label,B=2*F*Math.PI/Q-Math.PI/2,J=Math.cos(B),K=Math.sin(B);z.append("line").attr("x1",0).attr("y1",0).attr("x2",$*Z.axisScaleFactor*J).attr("y2",$*Z.axisScaleFactor*K).attr("class","radarAxisLine");let w=J>0.01?"start":J<-0.01?"end":"middle",Y=K>0.01?"hanging":K<-0.01?"auto":"central",N=4;z.append("text").text(H).attr("x",$*Z.axisLabelFactor*J+N*J).attr("y",$*Z.axisLabelFactor*K+N*K).attr("text-anchor",w).attr("dominant-baseline",Y).attr("class","radarAxisLabel")}},"drawAxes");function m(z,q,$,Z,Q,F,H){let B=q.length,J=Math.min(H.width,H.height)/2;$.forEach((K,w)=>{if(K.entries.length!==B)return;let Y=K.entries.map((N,E)=>{let L=2*Math.PI*E/B-Math.PI/2,U=l(N,Z,Q,J),g=U*Math.cos(L),u=U*Math.sin(L);return{x:g,y:u}});if(F==="circle")z.append("path").attr("d",p(Y,H.curveTension)).attr("class",`radarCurve-${w}`);else if(F==="polygon")z.append("polygon").attr("points",Y.map((N)=>`${N.x},${N.y}`).join(" ")).attr("class",`radarCurve-${w}`)})}X(m,"drawCurves");function l(z,q,$,Z){let Q=Math.min(Math.max(z,q),$);return Z*(Q-q)/($-q)}X(l,"relativeRadius");function p(z,q){let $=z.length,Z=`M${z[0].x},${z[0].y}`;for(let Q=0;Q<$;Q++){let F=z[(Q-1+$)%$],H=z[Q],B=z[(Q+1)%$],J=z[(Q+2)%$],K={x:H.x+(B.x-F.x)*q,y:H.y+(B.y-F.y)*q},w={x:B.x-(J.x-H.x)*q,y:B.y-(J.y-H.y)*q};Z+=` C${K.x},${K.y} ${w.x},${w.y} ${B.x},${B.y}`}return`${Z} Z`}X(p,"closedRoundCurve");function d(z,q,$,Z){if(!$)return;let Q=(Z.width/2+Z.marginRight)*3/4,F=-(Z.height/2+Z.marginTop)*3/4,H=20;q.forEach((B,J)=>{let K=z.append("g").attr("transform",`translate(${Q}, ${F+J*H})`);K.append("rect").attr("width",12).attr("height",12).attr("class",`radarLegendBox-${J}`),K.append("text").attr("x",16).attr("y",0).attr("class","radarLegendText").text(B.label)})}X(d,"drawLegend");var Jq={draw:zq},Xq=X((z,q)=>{let $="";for(let Z=0;Z<z.THEME_COLOR_LIMIT;Z++){let Q=z[`cScale${Z}`];$+=`
		.radarCurve-${Z} {
			color: ${Q};
			fill: ${Q};
			fill-opacity: ${q.curveOpacity};
			stroke: ${Q};
			stroke-width: ${q.curveStrokeWidth};
		}
		.radarLegendBox-${Z} {
			fill: ${Q};
			fill-opacity: ${q.curveOpacity};
			stroke: ${Q};
		}
		`}return $},"genIndexStyles"),Fq=X((z)=>{let q=M(),$=R(),Z=G(q,$.themeVariables),Q=G(Z.radar,z);return{themeVariables:Z,radarOptions:Q}},"buildRadarStyleOptions"),Hq=X(({radar:z}={})=>{let{themeVariables:q,radarOptions:$}=Fq(z);return`
	.radarTitle {
		font-size: ${q.fontSize};
		color: ${q.titleColor};
		dominant-baseline: hanging;
		text-anchor: middle;
	}
	.radarAxisLine {
		stroke: ${$.axisColor};
		stroke-width: ${$.axisStrokeWidth};
	}
	.radarAxisLabel {
		font-size: ${$.axisLabelFontSize}px;
		color: ${$.axisColor};
	}
	.radarGraticule {
		fill: ${$.graticuleColor};
		fill-opacity: ${$.graticuleOpacity};
		stroke: ${$.graticuleColor};
		stroke-width: ${$.graticuleStrokeWidth};
	}
	.radarLegendText {
		text-anchor: start;
		font-size: ${$.legendFontSize}px;
		dominant-baseline: hanging;
	}
	${Xq(q,$)}
	`},"styles"),hq={parser:$q,db:P,renderer:Jq,styles:Hq};export{hq as diagram};
