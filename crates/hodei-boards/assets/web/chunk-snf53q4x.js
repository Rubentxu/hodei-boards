import{B as Qq}from"./chunk-0wf7h4r9.js";import{D as yq}from"./chunk-1sxwpnpt.js";import{E as Jq}from"./chunk-ammqc663.js";import"./chunk-7gmmcg0z.js";import"./chunk-h4vhhwb0.js";import"./chunk-hh64x4fe.js";import"./chunk-6c9d1kam.js";import"./chunk-snkawnmp.js";import"./chunk-8c0ycgms.js";import"./chunk-g6t7q9at.js";import"./chunk-b65x1c29.js";import"./chunk-z6tv917f.js";import"./chunk-h4nsgdrq.js";import"./chunk-2yc4n0pf.js";import"./chunk-sj05rx6b.js";import"./chunk-tdzq9xch.js";import"./chunk-cackha18.js";import"./chunk-bamts59j.js";import"./chunk-0n3nsbmn.js";import{Zc as Xq,_c as Kq}from"./chunk-ss0yv0z8.js";import"./chunk-ybgv8pkr.js";import{$d as a,Ud as s,Zd as o,_d as n,ae as i,be as t,ce as e,de as qq,ee as $q,vd as l}from"./chunk-pj97qdeb.js";import{Qe as G,Te as d,me as I,xe as g}from"./chunk-1bcx34bp.js";import{lf as O}from"./chunk-a5dj264s.js";import"./chunk-hfs3xrkp.js";var Oq=l.pie,N={sections:new Map,showData:!1,config:Oq},f=N.sections,S=N.showData,xq=structuredClone(Oq),Hq=O(()=>structuredClone(xq),"getConfig"),Pq=O(()=>{f=new Map,S=N.showData,o()},"clear"),jq=O(({label:q,value:y})=>{if(y<0)throw Error(`"${q}" has invalid value: ${y}. Negative values are not allowed in pie charts. All slice values must be >= 0.`);if(!f.has(q))f.set(q,y),I.debug(`added new section: ${q}, with value: ${y}`)},"addSection"),kq=O(()=>f,"getSections"),vq=O((q)=>{S=q},"setShowData"),Wq=O(()=>S,"getShowData"),zq={getConfig:Hq,clear:Pq,setDiagramTitle:e,getDiagramTitle:qq,setAccTitle:n,getAccTitle:a,setAccDescription:i,getAccDescription:t,addSection:jq,getSections:kq,setShowData:vq,getShowData:Wq},fq=O((q,y)=>{Qq(q,y),y.setShowData(q.showData),q.sections.map(y.addSection)},"populateDb"),Iq={parse:O(async(q)=>{let y=await Jq("pie",q);I.debug(y),fq(y,zq)},"parse")},Aq=O((q)=>`
  .pieCircle{
    stroke: ${q.pieStrokeColor};
    stroke-width : ${q.pieStrokeWidth};
    opacity : ${q.pieOpacity};
  }
  .pieCircle.highlighted{
    scale: 1.05;
    opacity: 1;
  }
  .pieCircle.highlightedOnHover:hover{
    transition-duration: 250ms;
    scale: 1.05;
    opacity: 1;
  }
  .pieOuterCircle{
    stroke: ${q.pieOuterStrokeColor};
    stroke-width: ${q.pieOuterStrokeWidth};
    fill: none;
  }
  .pieTitleText {
    text-anchor: middle;
    font-size: ${q.pieTitleTextSize};
    fill: ${q.pieTitleTextColor};
    font-family: ${q.fontFamily};
  }
  .slice {
    font-family: ${q.fontFamily};
    fill: ${q.pieSectionTextColor};
    font-size:${q.pieSectionTextSize};
    // fill: white;
  }
  .legend text {
    fill: ${q.pieLegendTextColor};
    font-family: ${q.fontFamily};
    font-size: ${q.pieLegendTextSize};
  }
`,"getStyles"),Tq=Aq,bq=O((q)=>{let y=[...q.values()].reduce((J,Z)=>J+Z,0),D=[...q.entries()].map(([J,Z])=>({label:J,value:Z})).filter((J)=>J.value/y*100>=1);return d().value((J)=>J.value).sort(null)(D)},"createPieArcs"),Cq=O((q,y,D,p)=>{I.debug(`rendering pie chart
`+q);let J=p.db,Z=$q(),F=Kq(J.getConfig(),Z.pie),_=40,K=18,Y=4,x=450,H=x,A=yq(y),k=A.append("g");k.attr("transform","translate("+H/2+","+x/2+")");let{themeVariables:Q}=Z,[m]=Xq(Q.pieOuterStrokeWidth);m??=2;let{legendPosition:Yq,textPosition:u}=F,wq=F.donutHole>0&&F.donutHole<=0.9?F.donutHole:0,U=Math.min(H,x)/2-_,Mq=G().innerRadius(wq*U).outerRadius(U),Bq=G().innerRadius(U*u).outerRadius(U*u),P=k.append("g");P.append("circle").attr("cx",0).attr("cy",0).attr("r",U+m/2).attr("class","pieOuterCircle");let v=J.getSections(),Fq=bq(v),Uq=[Q.pie1,Q.pie2,Q.pie3,Q.pie4,Q.pie5,Q.pie6,Q.pie7,Q.pie8,Q.pie9,Q.pie10,Q.pie11,Q.pie12],T=0;v.forEach(($)=>{T+=$});let r=Fq.filter(($)=>($.data.value/T*100).toFixed(0)!=="0"),b=g(Uq).domain([...v.keys()]);P.selectAll("mySlices").data(r).enter().append("path").attr("d",Mq).attr("fill",($)=>{return b($.data.label)}).attr("class",($)=>{let X="pieCircle";if(F.highlightSlice==="hover")X+=" highlightedOnHover";else if(F.highlightSlice===$.data.label)X+=" highlighted";return X}),P.selectAll("mySlices").data(r).enter().append("text").text(($)=>{return($.data.value/T*100).toFixed(0)+"%"}).attr("transform",($)=>{return"translate("+Bq.centroid($)+")"}).style("text-anchor","middle").attr("class","slice");let Vq=k.append("text").text(J.getDiagramTitle()).attr("x",0).attr("y",-(x-50)/2).attr("class","pieTitleText"),j=[...v.entries()].map(([$,X])=>({label:$,value:X})),V=k.selectAll(".legend").data(j).enter().append("g").attr("class","legend");V.append("rect").attr("width",K).attr("height",K).style("fill",($)=>b($.label)).style("stroke",($)=>b($.label)),V.append("text").attr("x",K+Y).attr("y",K-Y).text(($)=>{if(J.getShowData())return`${$.label} [${$.value}]`;return $.label});let R=Math.max(...V.selectAll("text").nodes().map(($)=>$?.getBoundingClientRect().width??0)),W=x,C=H+_,z=K+Y,L=j.length*z;switch(Yq){case"center":V.attr("transform",($,X)=>{let w=z*j.length/2,M=-R/2-(K+Y),B=X*z-w;return"translate("+M+","+B+")"});break;case"top":W+=L,V.attr("transform",($,X)=>{let w=U,M=-R/2-(K+Y),B=X*z-w;return`translate(${M}, ${B})`}),P.attr("transform",()=>{return`translate(0, ${L+z})`});break;case"bottom":W+=L,V.attr("transform",($,X)=>{let w=-U-z,M=-R/2-(K+Y),B=X*z-w;return"translate("+M+","+B+")"});break;case"left":C+=K+Y+R,V.attr("transform",($,X)=>{let w=z*j.length/2,M=-U-(K+Y),B=X*z-w;return"translate("+M+","+B+")"}),P.attr("transform",()=>{return`translate(${R+K+Y}, 0)`});break;case"right":default:C+=K+Y+R,V.attr("transform",($,X)=>{let w=z*j.length/2,M=12*K,B=X*z-w;return"translate("+M+","+B+")"});break}let E=Vq.node()?.getBoundingClientRect().width??0,Zq=H/2-E/2,Rq=H/2+E/2,c=Math.min(0,Zq),h=Math.max(C,Rq)-c;A.attr("viewBox",`${c} 0 ${h} ${W}`),s(A,W,h,F.useMaxWidth)},"draw"),Lq={draw:Cq},X0={parser:Iq,db:zq,renderer:Lq,styles:Tq};export{X0 as diagram};
