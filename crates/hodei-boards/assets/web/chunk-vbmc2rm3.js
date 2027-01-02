import{D as h}from"./chunk-1sxwpnpt.js";import{Gd as z,Nd as g,Ud as R,Zd as p,ee as c,td as _}from"./chunk-pj97qdeb.js";import{me as N}from"./chunk-1bcx34bp.js";import{lf as w}from"./chunk-a5dj264s.js";var O="",Y="",C="",D=[],A=new Map,y=w((q)=>{return g(q,c())},"sanitizeText"),F=w((q)=>{switch(q.type){case"terminal":return{...q,value:y(q.value)};case"nonterminal":return{...q,name:y(q.name)};case"sequence":return{...q,elements:q.elements.map(F)};case"choice":return{...q,alternatives:q.alternatives.map(F)};case"optional":return{...q,element:F(q.element)};case"repetition":return{...q,element:F(q.element),separator:q.separator?F(q.separator):void 0};case"special":return{...q,text:y(q.text)}}},"sanitizeAstNode"),n=w(()=>{O="",Y="",C="",D.length=0,A.clear(),p(),N.debug("[Railroad] Database cleared")},"clear"),m=w((q)=>{O=y(q),N.debug("[Railroad] Title set:",q)},"setTitle"),u=w(()=>{return O},"getTitle"),l=w((q)=>{let $={...q,name:y(q.name),definition:F(q.definition),comment:q.comment?y(q.comment):void 0};if(N.debug("[Railroad] Adding rule:",$.name),A.has($.name))N.warn(`[Railroad] Rule '${$.name}' is already defined. Overwriting.`);D.push($),A.set($.name,$)},"addRule"),r=w(()=>{return D},"getRules"),i=w((q)=>{return A.get(q)},"getRule"),t=w((q)=>{Y=y(q).replace(/^\s+/g,""),N.debug("[Railroad] Accessibility title set:",q)},"setAccTitle"),a=w(()=>{return Y},"getAccTitle"),e=w((q)=>{C=y(q).replace(/\n\s+/g,`
`),N.debug("[Railroad] Accessibility description set:",q)},"setAccDescription"),qq=w(()=>{return C},"getAccDescription"),Jq=m,Zq=u,$q={clear:n,setTitle:m,getTitle:u,addRule:l,getRules:r,getRule:i,setAccTitle:t,getAccTitle:a,setAccDescription:e,getAccDescription:qq,setDiagramTitle:Jq,getDiagramTitle:Zq},U={compactMode:!1,padding:10,verticalSeparation:8,horizontalSeparation:10,arcRadius:10,fontSize:14,fontFamily:"monospace",terminalFill:"#FFFFC0",terminalStroke:"#000000",terminalTextColor:"#000000",nonTerminalFill:"#FFFFFF",nonTerminalStroke:"#000000",nonTerminalTextColor:"#000000",lineColor:"#000000",strokeWidth:2,markerFill:"#000000",commentFill:"#E8E8E8",commentStroke:"#888888",commentTextColor:"#666666",specialFill:"#F0E0FF",specialStroke:"#8800CC",ruleNameColor:"#000066",showMarkers:!0,markerRadius:5},Kq=/^#(?:[\da-f]{3,4}|[\da-f]{6}|[\da-f]{8})$|^(?:rgb|rgba|hsl|hsla|hwb|lab|lch|oklab|oklch)\([\d\s%+,./-]+\)$|^[a-z]+$/i,Qq=/^[\w "',.-]+$/,jq=new Set(["compactMode","padding","verticalSeparation","horizontalSeparation","arcRadius","fontSize","fontFamily","terminalFill","terminalStroke","terminalTextColor","nonTerminalFill","nonTerminalStroke","nonTerminalTextColor","lineColor","strokeWidth","markerFill","commentFill","commentStroke","commentTextColor","specialFill","specialStroke","ruleNameColor","showMarkers","markerRadius"]),d=w((q)=>{if(!q)return!1;return Object.keys(q).every(($)=>$==="railroad"||jq.has($))},"isRailroadStyleOptions"),Mq=w((q)=>{if(!q)return{};if("railroad"in q&&q.railroad)return q.railroad;return d(q)?q:{}},"extractRailroadOverrides"),Hq=w((q)=>{if(!q||d(q))return{};let{railroad:$,svgId:Q,theme:Z,look:J,...K}=q;return K},"extractThemeOverrides"),B=w((q,$)=>{if(typeof q!=="string")return $;let Q=q.trim();return Kq.test(Q)?Q:$},"sanitizeColorValue"),s=w((q,$)=>{if(typeof q!=="string")return $;let Q=q.trim();return Qq.test(Q)?Q:$},"sanitizeFontFamilyValue"),v=w((q,$)=>{let Q=typeof q==="number"?q:typeof q==="string"?Number.parseFloat(q):Number.NaN;return Number.isFinite(Q)&&Q>=0?Q:$},"sanitizeNumberValue"),Gq=w((q)=>{let $=typeof q==="number"?q:typeof q==="string"?Number.parseFloat(q):Number.NaN;return Number.isFinite($)&&$>0?$:void 0},"parseThemeFontSize"),Xq=w((q)=>{let $=s(q.fontFamily,U.fontFamily),Q=Gq(q.fontSize)??U.fontSize;return{...U,fontFamily:$,fontSize:Q,terminalFill:B(q.secondBkg??q.secondaryColor,U.terminalFill),terminalStroke:B(q.secondaryBorderColor??q.lineColor,U.terminalStroke),terminalTextColor:B(q.secondaryTextColor??q.textColor,U.terminalTextColor),nonTerminalFill:B(q.mainBkg??q.background,U.nonTerminalFill),nonTerminalStroke:B(q.primaryBorderColor??q.lineColor,U.nonTerminalStroke),nonTerminalTextColor:B(q.primaryTextColor??q.textColor,U.nonTerminalTextColor),lineColor:B(q.lineColor,U.lineColor),markerFill:B(q.lineColor,U.markerFill),commentFill:B(q.labelBackground??q.tertiaryColor,U.commentFill),commentStroke:B(q.tertiaryBorderColor??q.lineColor,U.commentStroke),commentTextColor:B(q.tertiaryTextColor??q.textColor,U.commentTextColor),specialFill:B(q.tertiaryColor??q.secondaryColor,U.specialFill),specialStroke:B(q.tertiaryBorderColor??q.secondaryBorderColor,U.specialStroke),ruleNameColor:B(q.titleColor??q.textColor,U.ruleNameColor)}},"buildThemeDefaults"),x=w((q)=>{let $=z(),Q={..._(),...$.themeVariables??{},...Hq(q)},Z=Xq(Q),J={...$.railroad??{},...Mq(q)};return{compactMode:J.compactMode??Z.compactMode,padding:v(J.padding,Z.padding),verticalSeparation:v(J.verticalSeparation,Z.verticalSeparation),horizontalSeparation:v(J.horizontalSeparation,Z.horizontalSeparation),arcRadius:v(J.arcRadius,Z.arcRadius),fontSize:v(J.fontSize,Z.fontSize),fontFamily:s(J.fontFamily,Z.fontFamily),terminalFill:B(J.terminalFill,Z.terminalFill),terminalStroke:B(J.terminalStroke,Z.terminalStroke),terminalTextColor:B(J.terminalTextColor,Z.terminalTextColor),nonTerminalFill:B(J.nonTerminalFill,Z.nonTerminalFill),nonTerminalStroke:B(J.nonTerminalStroke,Z.nonTerminalStroke),nonTerminalTextColor:B(J.nonTerminalTextColor,Z.nonTerminalTextColor),lineColor:B(J.lineColor,Z.lineColor),strokeWidth:v(J.strokeWidth,Z.strokeWidth),markerFill:B(J.markerFill,Z.markerFill),commentFill:B(J.commentFill,Z.commentFill),commentStroke:B(J.commentStroke,Z.commentStroke),commentTextColor:B(J.commentTextColor,Z.commentTextColor),specialFill:B(J.specialFill,Z.specialFill),specialStroke:B(J.specialStroke,Z.specialStroke),ruleNameColor:B(J.ruleNameColor,Z.ruleNameColor),showMarkers:J.showMarkers??Z.showMarkers,markerRadius:v(J.markerRadius,Z.markerRadius)}},"buildRailroadStyleOptions"),Sq=w((q)=>{let{fontFamily:$,fontSize:Q,terminalFill:Z,terminalStroke:J,terminalTextColor:K,nonTerminalFill:E,nonTerminalStroke:H,nonTerminalTextColor:j,lineColor:k,strokeWidth:X,markerFill:G,commentFill:I,commentStroke:M,commentTextColor:P,specialFill:T,specialStroke:W,ruleNameColor:L}=x(q);return`
  .railroad-diagram {
    font-family: ${$};
    font-size: ${Q}px;
  }

  .railroad-terminal rect {
    fill: ${Z};
    stroke: ${J};
    stroke-width: ${X}px;
  }

  .railroad-terminal text {
    fill: ${K};
    font-family: ${$};
    font-size: ${Q}px;
    text-anchor: middle;
    dominant-baseline: middle;
  }

  .railroad-nonterminal rect {
    fill: ${E};
    stroke: ${H};
    stroke-width: ${X}px;
  }

  .railroad-nonterminal text {
    fill: ${j};
    font-family: ${$};
    font-size: ${Q}px;
    text-anchor: middle;
    dominant-baseline: middle;
  }

  .railroad-line {
    stroke: ${k};
    stroke-width: ${X}px;
    fill: none;
  }

  .railroad-start circle,
  .railroad-end circle {
    fill: ${G};
  }

  .railroad-comment ellipse {
    fill: ${I};
    stroke: ${M};
    stroke-width: ${X}px;
  }

  .railroad-comment text {
    fill: ${P};
    font-style: italic;
    font-family: ${$};
    font-size: ${Q}px;
    text-anchor: middle;
    dominant-baseline: middle;
  }

  .railroad-special rect {
    fill: ${T};
    stroke: ${W};
    stroke-width: ${X}px;
    stroke-dasharray: 5,3;
  }

  .railroad-special text {
    fill: ${j};
    font-family: ${$};
    font-size: ${Q}px;
    text-anchor: middle;
    dominant-baseline: middle;
  }

  .railroad-rule-name {
    font-weight: bold;
    fill: ${L};
    font-family: ${$};
    font-size: ${Q}px;
  }

  .railroad-group {
    /* Grouping container, no specific styles */
  }
`},"getStyles"),S=class{constructor(){this.d=""}static{w(this,"PathBuilder")}moveTo(q,$){return this.d+=`M ${q} ${$} `,this}lineTo(q,$){return this.d+=`L ${q} ${$} `,this}horizontalTo(q){return this.d+=`H ${q} `,this}verticalTo(q){return this.d+=`V ${q} `,this}arcTo(q,$,Q,Z,J,K,E){return this.d+=`A ${q} ${$} ${Q} ${Z?1:0} ${J?1:0} ${K} ${E} `,this}build(){return this.d.trim()}},Bq=class{constructor(q,$=x()){this.textCache=new Map,this.svg=q,this.config=$}static{w(this,"RailroadRenderer")}measureText(q){if(this.textCache.has(q))return this.textCache.get(q);let $=this.svg.append("text").attr("font-family",this.config.fontFamily).attr("font-size",this.config.fontSize).text(q),Q=$.node().getBBox(),Z={width:Q.width,height:Q.height};return $.remove(),this.textCache.set(q,Z),Z}renderTerminal(q,$){let Q=this.measureText($),Z=Q.width+this.config.padding*2,J=Q.height+this.config.padding*2,K=q.append("g").attr("class","railroad-terminal");return K.append("rect").attr("x",0).attr("y",0).attr("width",Z).attr("height",J).attr("rx",10).attr("ry",10),K.append("text").attr("x",Z/2).attr("y",J/2).text($),{element:K.node(),dimensions:{width:Z,height:J,up:J/2,down:J/2}}}renderNonTerminal(q,$){let Q=this.measureText($),Z=Q.width+this.config.padding*2,J=Q.height+this.config.padding*2,K=q.append("g").attr("class","railroad-nonterminal");return K.append("rect").attr("x",0).attr("y",0).attr("width",Z).attr("height",J),K.append("text").attr("x",Z/2).attr("y",J/2).text($),{element:K.node(),dimensions:{width:Z,height:J,up:J/2,down:J/2}}}renderSequence(q,$){let Q=$.map((j)=>this.renderExpression(q,j)),Z=0,J=0,K=0;for(let j of Q)Z+=j.dimensions.width,J=Math.max(J,j.dimensions.up),K=Math.max(K,j.dimensions.down);Z+=(Q.length-1)*this.config.horizontalSeparation;let E=q.append("g").attr("class","railroad-sequence"),H=0;for(let j=0;j<Q.length;j++){let k=Q[j],X=J-k.dimensions.up;if(E.node().appendChild(k.element).setAttribute("transform",`translate(${H}, ${X})`),j<Q.length-1){let I=H+k.dimensions.width,M=I+this.config.horizontalSeparation,P=J;E.append("path").attr("class","railroad-line").attr("d",new S().moveTo(I,P).lineTo(M,P).build())}H+=k.dimensions.width+this.config.horizontalSeparation}return{element:E.node(),dimensions:{width:Z,height:J+K,up:J,down:K}}}renderChoice(q,$){let Q=$.map((G)=>this.renderExpression(q,G)),Z=0,J=0;for(let G of Q)Z=Math.max(Z,G.dimensions.width),J+=G.dimensions.height;J+=(Q.length-1)*this.config.verticalSeparation;let K=this.config.arcRadius,E=K*4,H=Z+E,j=q.append("g").attr("class","railroad-choice"),k=0,X=J/2;for(let G of Q){let I=k,M=I+G.dimensions.up,P=K*2+(Z-G.dimensions.width)/2;j.node().appendChild(G.element).setAttribute("transform",`translate(${P}, ${I})`);let W=new S,L=M>X;if(M===X)W.moveTo(0,X).lineTo(P,M);else W.moveTo(0,X).arcTo(K,K,0,!1,L,K,X+(L?K:-K)).lineTo(K,M-(L?K:-K)).arcTo(K,K,0,!1,!L,K*2,M).lineTo(P,M);j.append("path").attr("class","railroad-line").attr("d",W.build());let f=new S,b=P+G.dimensions.width,o=H-K*2;if(M===X)f.moveTo(b,M).lineTo(H,X);else f.moveTo(b,M).lineTo(o,M).arcTo(K,K,0,!1,!L,H-K,M+(L?-K:K)).lineTo(H-K,X+(L?K:-K)).arcTo(K,K,0,!1,L,H,X);j.append("path").attr("class","railroad-line").attr("d",f.build()),k+=G.dimensions.height+this.config.verticalSeparation}return{element:j.node(),dimensions:{width:H,height:J,up:X,down:J-X}}}renderOptional(q,$){let Q=this.renderExpression(q,$),Z=this.config.arcRadius,J=Z*2,K=Q.dimensions.width+Z*4,E=Q.dimensions.height+J,H=q.append("g").attr("class","railroad-optional"),j=Z*2,k=J;H.node().appendChild(Q.element).setAttribute("transform",`translate(${j}, ${k})`);let G=k+Q.dimensions.up,I=new S().moveTo(0,G).lineTo(Z*2,G);H.append("path").attr("class","railroad-line").attr("d",I.build());let M=new S().moveTo(j+Q.dimensions.width,G).lineTo(K,G);H.append("path").attr("class","railroad-line").attr("d",M.build());let P=new S().moveTo(0,G).arcTo(Z,Z,0,!1,!1,Z,G-Z).lineTo(Z,Z).arcTo(Z,Z,0,!1,!0,Z*2,0).lineTo(K-Z*2,0).arcTo(Z,Z,0,!1,!0,K-Z,Z).lineTo(K-Z,G-Z).arcTo(Z,Z,0,!1,!1,K,G);return H.append("path").attr("class","railroad-line").attr("d",P.build()),{element:H.node(),dimensions:{width:K,height:E,up:G,down:E-G}}}renderRepetition(q,$,Q){let Z=this.renderExpression(q,$),J=this.config.arcRadius,K=J*2,E=Z.dimensions.width+J*4,H=Q===0,j=Z.dimensions.height+K+(H?K:0),k=q.append("g").attr("class","railroad-repetition"),X=J*2,G=H?K:0;k.node().appendChild(Z.element).setAttribute("transform",`translate(${X}, ${G})`);let M=G+Z.dimensions.up;k.append("path").attr("class","railroad-line").attr("d",new S().moveTo(0,M).lineTo(J*2,M).build()),k.append("path").attr("class","railroad-line").attr("d",new S().moveTo(X+Z.dimensions.width,M).lineTo(E,M).build());let P=G+Z.dimensions.height+J,T=new S().moveTo(X+Z.dimensions.width,M).arcTo(J,J,0,!1,!0,X+Z.dimensions.width+J,M+J).lineTo(X+Z.dimensions.width+J,P).arcTo(J,J,0,!1,!0,X+Z.dimensions.width,P+J).lineTo(J*2,P+J).arcTo(J,J,0,!1,!0,J,P).lineTo(J,M+J).arcTo(J,J,0,!1,!0,J*2,M);if(k.append("path").attr("class","railroad-line").attr("d",T.build()),H){let W=new S().moveTo(0,M).arcTo(J,J,0,!1,!1,J,M-J).lineTo(J,J).arcTo(J,J,0,!1,!0,J*2,0).lineTo(E-J*2,0).arcTo(J,J,0,!1,!0,E-J,J).lineTo(E-J,M-J).arcTo(J,J,0,!1,!1,E,M);k.append("path").attr("class","railroad-line").attr("d",W.build())}return{element:k.node(),dimensions:{width:E,height:j,up:M,down:j-M}}}renderSpecial(q,$){let Q=this.measureText("? "+$+" ?"),Z=Q.width+this.config.padding*2,J=Q.height+this.config.padding*2,K=q.append("g").attr("class","railroad-special");return K.append("rect").attr("x",0).attr("y",0).attr("width",Z).attr("height",J),K.append("text").attr("x",Z/2).attr("y",J/2).text("? "+$+" ?"),{element:K.node(),dimensions:{width:Z,height:J,up:J/2,down:J/2}}}renderExpression(q,$){switch($.type){case"terminal":return this.renderTerminal(q,$.value);case"nonterminal":return this.renderNonTerminal(q,$.name);case"sequence":return this.renderSequence(q,$.elements);case"choice":return this.renderChoice(q,$.alternatives);case"optional":return this.renderOptional(q,$.element);case"repetition":return this.renderRepetition(q,$.element,$.min);case"special":return this.renderSpecial(q,$.text);default:throw Error(`Unknown node type: ${$.type}`)}}renderRule(q,$){let Q=this.svg.append("g").attr("class","railroad-rule").attr("transform",`translate(0, ${$})`),Z=q.name+" =",J=this.measureText(Z).width+20,K=J+20,E=Q.append("g"),H=this.renderExpression(E,q.definition),j=Math.max(20,H.dimensions.up),k=j-H.dimensions.up;return E.attr("transform",`translate(${K}, ${k})`),Q.append("g").attr("class","railroad-rule-name-group").append("text").attr("class","railroad-rule-name").attr("x",0).attr("y",j).text(Z),Q.append("g").attr("class","railroad-start").append("circle").attr("cx",J).attr("cy",j).attr("r",this.config.markerRadius),Q.append("g").attr("class","railroad-end").append("circle").attr("cx",K+H.dimensions.width+10).attr("cy",j).attr("r",this.config.markerRadius),Q.append("path").attr("class","railroad-line").attr("d",new S().moveTo(J+this.config.markerRadius,j).lineTo(K,j).build()),Q.append("path").attr("class","railroad-line").attr("d",new S().moveTo(K+H.dimensions.width,j).lineTo(K+H.dimensions.width+10-this.config.markerRadius,j).build()),{height:Math.max(40,k+H.dimensions.height+this.config.padding*2),width:K+H.dimensions.width+10+this.config.markerRadius}}renderDiagram(q){let $=this.config.padding,Q=0;for(let Z of q){let J=this.renderRule(Z,$);$+=J.height+this.config.verticalSeparation,Q=Math.max(Q,J.width)}return{width:Q+this.config.padding*2,height:$+this.config.padding}}},V=w((q,$,Q)=>{R(q,$.height,$.width,Q),q.attr("viewBox",`0 0 ${$.width} ${$.height}`)},"configureRailroadSvgSize"),wq=w((q,$,Q)=>{N.debug(`[Railroad] Rendering diagram
`+q);try{let Z=h($);Z.attr("class","railroad-diagram");let K=z().railroad?.useMaxWidth??!0,E=$q.getRules();if(N.debug(`[Railroad] Rendering ${E.length} rules`),E.length===0){N.warn("[Railroad] No rules to render"),V(Z,{height:100,width:200},K);return}let j=new Bq(Z,x()).renderDiagram(E);V(Z,j,K),N.debug("[Railroad] Render complete")}catch(Z){throw N.error("[Railroad] Render error:",Z),Z}},"draw"),Nq={draw:wq};
export{$q as d,Sq as e,Nq as f};
