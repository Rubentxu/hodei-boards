import{ka as Lq}from"./chunk-b5kwzrw2.js";import{la as Eq,ma as Cq,na as Pq,qa as e}from"./chunk-435j4k0p.js";import"./chunk-ybgv8pkr.js";import{$d as Iq,Ud as Uq,Zd as Yq,_d as Mq,ae as Nq,be as Rq,ce as Wq,de as Fq,ee as g}from"./chunk-pj97qdeb.js";import{Qe as n,se as k}from"./chunk-1bcx34bp.js";import{lf as J}from"./chunk-a5dj264s.js";import"./chunk-hfs3xrkp.js";var o=function(){var q=J(function(U,G,X,B){for(X=X||{},B=U.length;B--;X[U[B]]=G);return X},"o"),K=[6,8,10,11,12,14,16,17,18],Q=[1,9],N=[1,10],Z=[1,11],Y=[1,12],R=[1,13],H=[1,14],W={trace:J(function(){},"trace"),yy:{},symbols_:{error:2,start:3,journey:4,document:5,EOF:6,line:7,SPACE:8,statement:9,NEWLINE:10,title:11,acc_title:12,acc_title_value:13,acc_descr:14,acc_descr_value:15,acc_descr_multiline_value:16,section:17,taskName:18,taskData:19,$accept:0,$end:1},terminals_:{2:"error",4:"journey",6:"EOF",8:"SPACE",10:"NEWLINE",11:"title",12:"acc_title",13:"acc_title_value",14:"acc_descr",15:"acc_descr_value",16:"acc_descr_multiline_value",17:"section",18:"taskName",19:"taskData"},productions_:[0,[3,3],[5,0],[5,2],[7,2],[7,1],[7,1],[7,1],[9,1],[9,2],[9,2],[9,1],[9,1],[9,2]],performAction:J(function(G,X,B,M,I,z,L){var C=z.length-1;switch(I){case 1:return z[C-1];case 2:this.$=[];break;case 3:z[C-1].push(z[C]),this.$=z[C-1];break;case 4:case 5:this.$=z[C];break;case 6:case 7:this.$=[];break;case 8:M.setDiagramTitle(z[C].substr(6)),this.$=z[C].substr(6);break;case 9:this.$=z[C].trim(),M.setAccTitle(this.$);break;case 10:case 11:this.$=z[C].trim(),M.setAccDescription(this.$);break;case 12:M.addSection(z[C].substr(8)),this.$=z[C].substr(8);break;case 13:M.addTask(z[C-1],z[C]),this.$="task";break}},"anonymous"),table:[{3:1,4:[1,2]},{1:[3]},q(K,[2,2],{5:3}),{6:[1,4],7:5,8:[1,6],9:7,10:[1,8],11:Q,12:N,14:Z,16:Y,17:R,18:H},q(K,[2,7],{1:[2,1]}),q(K,[2,3]),{9:15,11:Q,12:N,14:Z,16:Y,17:R,18:H},q(K,[2,5]),q(K,[2,6]),q(K,[2,8]),{13:[1,16]},{15:[1,17]},q(K,[2,11]),q(K,[2,12]),{19:[1,18]},q(K,[2,4]),q(K,[2,9]),q(K,[2,10]),q(K,[2,13])],defaultActions:{},parseError:J(function(G,X){if(X.recoverable)this.trace(G);else{var B=Error(G);throw B.hash=X,B}},"parseError"),parse:J(function(G){var X=this,B=[0],M=[],I=[null],z=[],L=this.table,C="",w=0,Kq=0,Zq=0,jq=2,Gq=1,Sq=z.slice.call(arguments,1),P=Object.create(this.lexer),$={yy:{}};for(var m in this.yy)if(Object.prototype.hasOwnProperty.call(this.yy,m))$.yy[m]=this.yy[m];if(P.setInput(G,$.yy),$.yy.lexer=P,$.yy.parser=this,typeof P.yylloc>"u")P.yylloc={};var l=P.yylloc;z.push(l);var Tq=P.options&&P.options.ranges;if(typeof $.yy.parseError==="function")this.parseError=$.yy.parseError;else this.parseError=Object.getPrototypeOf(this).parseError;function wq(O){B.length=B.length-2*O,I.length=I.length-O,z.length=z.length-O}J(wq,"popStack");function Xq(){var O=M.pop()||P.lex()||Gq;if(typeof O!=="number"){if(O instanceof Array)M=O,O=M.pop();O=X.symbols_[O]||O}return O}J(Xq,"lex");var V,i,b,A,oq,r,u={},_,S,Jq,p;while(!0){if(b=B[B.length-1],this.defaultActions[b])A=this.defaultActions[b];else{if(V===null||typeof V>"u")V=Xq();A=L[b]&&L[b][V]}if(typeof A>"u"||!A.length||!A[0]){var c="";p=[];for(_ in L[b])if(this.terminals_[_]&&_>jq)p.push("'"+this.terminals_[_]+"'");if(P.showPosition)c="Parse error on line "+(w+1)+`:
`+P.showPosition()+`
Expecting `+p.join(", ")+", got '"+(this.terminals_[V]||V)+"'";else c="Parse error on line "+(w+1)+": Unexpected "+(V==Gq?"end of input":"'"+(this.terminals_[V]||V)+"'");this.parseError(c,{text:P.match,token:this.terminals_[V]||V,line:P.yylineno,loc:l,expected:p})}if(A[0]instanceof Array&&A.length>1)throw Error("Parse Error: multiple actions possible at state: "+b+", token: "+V);switch(A[0]){case 1:if(B.push(V),I.push(P.yytext),z.push(P.yylloc),B.push(A[1]),V=null,!i){if(Kq=P.yyleng,C=P.yytext,w=P.yylineno,l=P.yylloc,Zq>0)Zq--}else V=i,i=null;break;case 2:if(S=this.productions_[A[1]][1],u.$=I[I.length-S],u._$={first_line:z[z.length-(S||1)].first_line,last_line:z[z.length-1].last_line,first_column:z[z.length-(S||1)].first_column,last_column:z[z.length-1].last_column},Tq)u._$.range=[z[z.length-(S||1)].range[0],z[z.length-1].range[1]];if(r=this.performAction.apply(u,[C,Kq,w,$.yy,A[1],I,z].concat(Sq)),typeof r<"u")return r;if(S)B=B.slice(0,-1*S*2),I=I.slice(0,-1*S),z=z.slice(0,-1*S);B.push(this.productions_[A[1]][0]),I.push(u.$),z.push(u._$),Jq=L[B[B.length-2]][B[B.length-1]],B.push(Jq);break;case 3:return!0}}return!0},"parse")},F=function(){var U={EOF:1,parseError:J(function(X,B){if(this.yy.parser)this.yy.parser.parseError(X,B);else throw Error(X)},"parseError"),setInput:J(function(G,X){if(this.yy=X||this.yy||{},this._input=G,this._more=this._backtrack=this.done=!1,this.yylineno=this.yyleng=0,this.yytext=this.matched=this.match="",this.conditionStack=["INITIAL"],this.yylloc={first_line:1,first_column:0,last_line:1,last_column:0},this.options.ranges)this.yylloc.range=[0,0];return this.offset=0,this},"setInput"),input:J(function(){var G=this._input[0];this.yytext+=G,this.yyleng++,this.offset++,this.match+=G,this.matched+=G;var X=G.match(/(?:\r\n?|\n).*/g);if(X)this.yylineno++,this.yylloc.last_line++;else this.yylloc.last_column++;if(this.options.ranges)this.yylloc.range[1]++;return this._input=this._input.slice(1),G},"input"),unput:J(function(G){var X=G.length,B=G.split(/(?:\r\n?|\n)/g);this._input=G+this._input,this.yytext=this.yytext.substr(0,this.yytext.length-X),this.offset-=X;var M=this.match.split(/(?:\r\n?|\n)/g);if(this.match=this.match.substr(0,this.match.length-1),this.matched=this.matched.substr(0,this.matched.length-1),B.length-1)this.yylineno-=B.length-1;var I=this.yylloc.range;if(this.yylloc={first_line:this.yylloc.first_line,last_line:this.yylineno+1,first_column:this.yylloc.first_column,last_column:B?(B.length===M.length?this.yylloc.first_column:0)+M[M.length-B.length].length-B[0].length:this.yylloc.first_column-X},this.options.ranges)this.yylloc.range=[I[0],I[0]+this.yyleng-X];return this.yyleng=this.yytext.length,this},"unput"),more:J(function(){return this._more=!0,this},"more"),reject:J(function(){if(this.options.backtrack_lexer)this._backtrack=!0;else return this.parseError("Lexical error on line "+(this.yylineno+1)+`. You can only invoke reject() in the lexer when the lexer is of the backtracking persuasion (options.backtrack_lexer = true).
`+this.showPosition(),{text:"",token:null,line:this.yylineno});return this},"reject"),less:J(function(G){this.unput(this.match.slice(G))},"less"),pastInput:J(function(){var G=this.matched.substr(0,this.matched.length-this.match.length);return(G.length>20?"...":"")+G.substr(-20).replace(/\n/g,"")},"pastInput"),upcomingInput:J(function(){var G=this.match;if(G.length<20)G+=this._input.substr(0,20-G.length);return(G.substr(0,20)+(G.length>20?"...":"")).replace(/\n/g,"")},"upcomingInput"),showPosition:J(function(){var G=this.pastInput(),X=Array(G.length+1).join("-");return G+this.upcomingInput()+`
`+X+"^"},"showPosition"),test_match:J(function(G,X){var B,M,I;if(this.options.backtrack_lexer){if(I={yylineno:this.yylineno,yylloc:{first_line:this.yylloc.first_line,last_line:this.last_line,first_column:this.yylloc.first_column,last_column:this.yylloc.last_column},yytext:this.yytext,match:this.match,matches:this.matches,matched:this.matched,yyleng:this.yyleng,offset:this.offset,_more:this._more,_input:this._input,yy:this.yy,conditionStack:this.conditionStack.slice(0),done:this.done},this.options.ranges)I.yylloc.range=this.yylloc.range.slice(0)}if(M=G[0].match(/(?:\r\n?|\n).*/g),M)this.yylineno+=M.length;if(this.yylloc={first_line:this.yylloc.last_line,last_line:this.yylineno+1,first_column:this.yylloc.last_column,last_column:M?M[M.length-1].length-M[M.length-1].match(/\r?\n?/)[0].length:this.yylloc.last_column+G[0].length},this.yytext+=G[0],this.match+=G[0],this.matches=G,this.yyleng=this.yytext.length,this.options.ranges)this.yylloc.range=[this.offset,this.offset+=this.yyleng];if(this._more=!1,this._backtrack=!1,this._input=this._input.slice(G[0].length),this.matched+=G[0],B=this.performAction.call(this,this.yy,this,X,this.conditionStack[this.conditionStack.length-1]),this.done&&this._input)this.done=!1;if(B)return B;else if(this._backtrack){for(var z in I)this[z]=I[z];return!1}return!1},"test_match"),next:J(function(){if(this.done)return this.EOF;if(!this._input)this.done=!0;var G,X,B,M;if(!this._more)this.yytext="",this.match="";var I=this._currentRules();for(var z=0;z<I.length;z++)if(B=this._input.match(this.rules[I[z]]),B&&(!X||B[0].length>X[0].length)){if(X=B,M=z,this.options.backtrack_lexer)if(G=this.test_match(B,I[z]),G!==!1)return G;else if(this._backtrack){X=!1;continue}else return!1;else if(!this.options.flex)break}if(X){if(G=this.test_match(X,I[M]),G!==!1)return G;return!1}if(this._input==="")return this.EOF;else return this.parseError("Lexical error on line "+(this.yylineno+1)+`. Unrecognized text.
`+this.showPosition(),{text:"",token:null,line:this.yylineno})},"next"),lex:J(function(){var X=this.next();if(X)return X;else return this.lex()},"lex"),begin:J(function(X){this.conditionStack.push(X)},"begin"),popState:J(function(){var X=this.conditionStack.length-1;if(X>0)return this.conditionStack.pop();else return this.conditionStack[0]},"popState"),_currentRules:J(function(){if(this.conditionStack.length&&this.conditionStack[this.conditionStack.length-1])return this.conditions[this.conditionStack[this.conditionStack.length-1]].rules;else return this.conditions.INITIAL.rules},"_currentRules"),topState:J(function(X){if(X=this.conditionStack.length-1-Math.abs(X||0),X>=0)return this.conditionStack[X];else return"INITIAL"},"topState"),pushState:J(function(X){this.begin(X)},"pushState"),stateStackSize:J(function(){return this.conditionStack.length},"stateStackSize"),options:{"case-insensitive":!0},performAction:J(function(X,B,M,I){var z=I;switch(M){case 0:break;case 1:break;case 2:return 10;case 3:break;case 4:break;case 5:return 4;case 6:return 11;case 7:return this.begin("acc_title"),12;break;case 8:return this.popState(),"acc_title_value";break;case 9:return this.begin("acc_descr"),14;break;case 10:return this.popState(),"acc_descr_value";break;case 11:this.begin("acc_descr_multiline");break;case 12:this.popState();break;case 13:return"acc_descr_multiline_value";case 14:return 17;case 15:return 18;case 16:return 19;case 17:return":";case 18:return 6;case 19:return"INVALID"}},"anonymous"),rules:[/^(?:%(?!\{)[^\n]*)/i,/^(?:[^\}]%%[^\n]*)/i,/^(?:[\n]+)/i,/^(?:\s+)/i,/^(?:#[^\n]*)/i,/^(?:journey\b)/i,/^(?:title\s[^#\n;]+)/i,/^(?:accTitle\s*:\s*)/i,/^(?:(?!\n||)*[^\n]*)/i,/^(?:accDescr\s*:\s*)/i,/^(?:(?!\n||)*[^\n]*)/i,/^(?:accDescr\s*\{\s*)/i,/^(?:[\}])/i,/^(?:[^\}]*)/i,/^(?:section\s[^#:\n;]+)/i,/^(?:[^#:\n;]+)/i,/^(?::[^#\n;]+)/i,/^(?::)/i,/^(?:$)/i,/^(?:.)/i],conditions:{acc_descr_multiline:{rules:[12,13],inclusive:!1},acc_descr:{rules:[10],inclusive:!1},acc_title:{rules:[8],inclusive:!1},INITIAL:{rules:[0,1,2,3,4,5,6,7,9,11,14,15,16,17,18,19],inclusive:!0}}};return U}();W.lexer=F;function E(){this.yy={}}return J(E,"Parser"),E.prototype=W,W.Parser=E,new E}();o.parser=o;var Dq=o,h="",t=[],y=[],f=[],$q=J(function(){t.length=0,y.length=0,h="",f.length=0,Yq()},"clear"),bq=J(function(q){h=q,t.push(q)},"addSection"),gq=J(function(){return t},"getSections"),uq=J(function(){let q=Qq(),K=100,Q=0;while(!q&&Q<K)q=Qq(),Q++;return y.push(...f),y},"getTasks"),hq=J(function(){let q=[];return y.forEach((Q)=>{if(Q.people)q.push(...Q.people)}),[...new Set(q)].sort()},"updateActors"),yq=J(function(q,K){let Q=K.substr(1).split(":"),N=0,Z=[];if(Q.length===1)N=Number(Q[0]),Z=[];else N=Number(Q[0]),Z=Q[1].split(",");let Y=Z.map((H)=>H.trim()),R={section:h,type:h,people:Y,task:q,score:N};f.push(R)},"addTask"),fq=J(function(q){let K={section:h,type:h,description:q,task:q,classes:[]};y.push(K)},"addTaskOrg"),Qq=J(function(){let q=J(function(Q){return f[Q].processed},"compileTask"),K=!0;for(let[Q,N]of f.entries())q(Q),K=K&&N.processed;return K},"compileTasks"),xq=J(function(){return hq()},"getActors"),Bq={getConfig:J(()=>g().journey,"getConfig"),clear:$q,setDiagramTitle:Wq,getDiagramTitle:Fq,setAccTitle:Mq,getAccTitle:Iq,setAccDescription:Nq,getAccDescription:Rq,addSection:bq,getSections:gq,getTasks:uq,addTask:yq,addTaskOrg:fq,getActors:xq},_q=J((q)=>`.label {
    font-family: ${q.fontFamily};
    color: ${q.textColor};
  }
  .mouth {
    stroke: #666;
  }

  line {
    stroke: ${q.textColor}
  }

  .legend {
    fill: ${q.textColor};
    font-family: ${q.fontFamily};
  }

  .label text {
    fill: #333;
  }
  .label {
    color: ${q.textColor}
  }

  .face {
    ${q.faceColor?`fill: ${q.faceColor}`:"fill: #FFF8DC"};
    stroke: #999;
  }

  .node rect,
  .node circle,
  .node ellipse,
  .node polygon,
  .node path {
    fill: ${q.mainBkg};
    stroke: ${q.nodeBorder};
    stroke-width: 1px;
  }

  .node .label {
    text-align: center;
  }
  .node.clickable {
    cursor: pointer;
  }

  .arrowheadPath {
    fill: ${q.arrowheadColor};
  }

  .edgePaths .path {
    stroke: ${q.lineColor};
    stroke-width: 1.5px;
  }

  .flowchart-link {
    stroke: ${q.lineColor};
    fill: none;
  }

  .edgeLabel {
    background-color: ${q.edgeLabelBackground};
    rect {
      opacity: 0.5;
    }
    text-align: center;
  }

  .cluster rect {
  }

  .cluster text {
    fill: ${q.titleColor};
  }

  div.mermaidTooltip {
    position: absolute;
    text-align: center;
    max-width: 200px;
    padding: 2px;
    font-family: ${q.fontFamily};
    font-size: 12px;
    background: ${q.tertiaryColor};
    border: 1px solid ${q.border2};
    border-radius: 2px;
    pointer-events: none;
    z-index: 100;
  }

  .task-type-0, .section-type-0  {
    ${q.fillType0?`fill: ${q.fillType0}`:""};
  }
  .task-type-1, .section-type-1  {
    ${q.fillType0?`fill: ${q.fillType1}`:""};
  }
  .task-type-2, .section-type-2  {
    ${q.fillType0?`fill: ${q.fillType2}`:""};
  }
  .task-type-3, .section-type-3  {
    ${q.fillType0?`fill: ${q.fillType3}`:""};
  }
  .task-type-4, .section-type-4  {
    ${q.fillType0?`fill: ${q.fillType4}`:""};
  }
  .task-type-5, .section-type-5  {
    ${q.fillType0?`fill: ${q.fillType5}`:""};
  }
  .task-type-6, .section-type-6  {
    ${q.fillType0?`fill: ${q.fillType6}`:""};
  }
  .task-type-7, .section-type-7  {
    ${q.fillType0?`fill: ${q.fillType7}`:""};
  }

  .actor-0 {
    ${q.actor0?`fill: ${q.actor0}`:""};
  }
  .actor-1 {
    ${q.actor1?`fill: ${q.actor1}`:""};
  }
  .actor-2 {
    ${q.actor2?`fill: ${q.actor2}`:""};
  }
  .actor-3 {
    ${q.actor3?`fill: ${q.actor3}`:""};
  }
  .actor-4 {
    ${q.actor4?`fill: ${q.actor4}`:""};
  }
  .actor-5 {
    ${q.actor5?`fill: ${q.actor5}`:""};
  }
  ${Lq()}
`,"getStyles"),pq=_q,qq=J(function(q,K){return Eq(q,K)},"drawRect"),kq=J(function(q,K){let N=q.append("circle").attr("cx",K.cx).attr("cy",K.cy).attr("class","face").attr("r",15).attr("stroke-width",2).attr("overflow","visible"),Z=q.append("g");Z.append("circle").attr("cx",K.cx-5).attr("cy",K.cy-5).attr("r",1.5).attr("stroke-width",2).attr("fill","#666").attr("stroke","#666"),Z.append("circle").attr("cx",K.cx+5).attr("cy",K.cy-5).attr("r",1.5).attr("stroke-width",2).attr("fill","#666").attr("stroke","#666");function Y(W){let F=n().startAngle(Math.PI/2).endAngle(3*(Math.PI/2)).innerRadius(7.5).outerRadius(6.8181818181818175);W.append("path").attr("class","mouth").attr("d",F).attr("transform","translate("+K.cx+","+(K.cy+2)+")")}J(Y,"smile");function R(W){let F=n().startAngle(3*Math.PI/2).endAngle(5*(Math.PI/2)).innerRadius(7.5).outerRadius(6.8181818181818175);W.append("path").attr("class","mouth").attr("d",F).attr("transform","translate("+K.cx+","+(K.cy+7)+")")}J(R,"sad");function H(W){W.append("line").attr("class","mouth").attr("stroke",2).attr("x1",K.cx-5).attr("y1",K.cy+7).attr("x2",K.cx+5).attr("y2",K.cy+7).attr("class","mouth").attr("stroke-width","1px").attr("stroke","#666")}if(J(H,"ambivalent"),K.score>3)Y(Z);else if(K.score<3)R(Z);else H(Z);return N},"drawFace"),Vq=J(function(q,K){let Q=q.append("circle");if(Q.attr("cx",K.cx),Q.attr("cy",K.cy),Q.attr("class","actor-"+K.pos),Q.attr("fill",K.fill),Q.attr("stroke",K.stroke),Q.attr("r",K.r),Q.class!==void 0)Q.attr("class",Q.class);if(K.title!==void 0)Q.append("title").text(K.title);return Q},"drawCircle"),Aq=J(function(q,K){return Pq(q,K)},"drawText"),dq=J(function(q,K){function Q(Z,Y,R,H,W){return Z+","+Y+" "+(Z+R)+","+Y+" "+(Z+R)+","+(Y+H-W)+" "+(Z+R-W*1.2)+","+(Y+H)+" "+Z+","+(Y+H)}J(Q,"genPoints");let N=q.append("polygon");N.attr("points",Q(K.x,K.y,50,20,7)),N.attr("class","labelBox"),K.y=K.y+K.labelMargin,K.x=K.x+0.5*K.labelMargin,Aq(q,K)},"drawLabel"),mq=J(function(q,K,Q){let N=q.append("g"),Z=e();Z.x=K.x,Z.y=K.y,Z.fill=K.fill,Z.width=Q.width*K.taskCount+Q.diagramMarginX*(K.taskCount-1),Z.height=Q.height,Z.class="journey-section section-type-"+K.num,Z.rx=3,Z.ry=3,qq(N,Z),Oq(Q)(K.text,N,Z.x,Z.y,Z.width,Z.height,{class:"journey-section section-type-"+K.num},Q,K.colour)},"drawSection"),a=-1,lq=J(function(q,K,Q,N){let Z=K.x+Q.width/2,Y=q.append("g");a++;let R=450;Y.append("line").attr("id",N+"-task"+a).attr("x1",Z).attr("y1",K.y).attr("x2",Z).attr("y2",R).attr("class","task-line").attr("stroke-width","1px").attr("stroke-dasharray","4 2").attr("stroke","#666"),kq(Y,{cx:Z,cy:300+(5-K.score)*30,score:K.score});let H=e();H.x=K.x,H.y=K.y,H.fill=K.fill,H.width=Q.width,H.height=Q.height,H.class="task task-type-"+K.num,H.rx=3,H.ry=3,qq(Y,H);let W=K.x+14;K.people.forEach((F)=>{let E=K.actors[F].color,U={cx:W,cy:K.y,r:7,fill:E,stroke:"#000",title:F,pos:K.actors[F].position};Vq(Y,U),W+=10}),Oq(Q)(K.task,Y,H.x,H.y,H.width,H.height,{class:"task"},Q,K.colour)},"drawTask"),iq=J(function(q,K){Cq(q,K)},"drawBackgroundRect"),Oq=function(){function q(Z,Y,R,H,W,F,E,U){let G=Y.append("text").attr("x",R+W/2).attr("y",H+F/2+5).style("font-color",U).style("text-anchor","middle").text(Z);N(G,E)}J(q,"byText");function K(Z,Y,R,H,W,F,E,U,G){let{taskFontSize:X,taskFontFamily:B}=U,M=Z.split(/<br\s*\/?>/gi);for(let I=0;I<M.length;I++){let z=I*X-X*(M.length-1)/2,L=Y.append("text").attr("x",R+W/2).attr("y",H).attr("fill",G).style("text-anchor","middle").style("font-size",X).style("font-family",B);L.append("tspan").attr("x",R+W/2).attr("dy",z).text(M[I]),L.attr("y",H+F/2).attr("dominant-baseline","central").attr("alignment-baseline","central"),N(L,E)}}J(K,"byTspan");function Q(Z,Y,R,H,W,F,E,U){let G=Y.append("switch"),B=G.append("foreignObject").attr("x",R).attr("y",H).attr("width",W).attr("height",F).attr("position","fixed").append("xhtml:div").style("display","table").style("height","100%").style("width","100%");B.append("div").attr("class","label").style("display","table-cell").style("text-align","center").style("vertical-align","middle").text(Z),K(Z,G,R,H,W,F,E,U),N(B,E)}J(Q,"byFo");function N(Z,Y){for(let R in Y)if(R in Y)Z.attr(R,Y[R])}return J(N,"_setTextAttrs"),function(Z){return Z.textPlacement==="fo"?Q:Z.textPlacement==="old"?q:K}}(),rq=J(function(q,K){a=-1,q.append("defs").append("marker").attr("id",K+"-arrowhead").attr("refX",5).attr("refY",2).attr("markerWidth",6).attr("markerHeight",4).attr("orient","auto").append("path").attr("d","M 0,0 V 4 L6,2 Z")},"initGraphics"),x={drawRect:qq,drawCircle:Vq,drawSection:mq,drawText:Aq,drawLabel:dq,drawTask:lq,drawBackgroundRect:iq,initGraphics:rq},cq=J(function(q){Object.keys(q).forEach(function(Q){j[Q]=q[Q]})},"setConf"),T={},d=0;function vq(q){let K=g().journey,Q=K.maxLabelWidth;d=0;let N=60;Object.keys(T).forEach((Z)=>{let Y=T[Z].color,R={cx:20,cy:N,r:7,fill:Y,stroke:"#000",pos:T[Z].position};x.drawCircle(q,R);let H=q.append("text").attr("visibility","hidden").text(Z),W=H.node().getBoundingClientRect().width;H.remove();let F=[];if(W<=Q)F=[Z];else{let E=Z.split(" "),U="";if(H=q.append("text").attr("visibility","hidden"),E.forEach((G)=>{let X=U?`${U} ${G}`:G;if(H.text(X),H.node().getBoundingClientRect().width>Q){if(U)F.push(U);if(U=G,H.text(G),H.node().getBoundingClientRect().width>Q){let M="";for(let I of G)if(M+=I,H.text(M+"-"),H.node().getBoundingClientRect().width>Q)F.push(M.slice(0,-1)+"-"),M=I;U=M}}else U=X}),U)F.push(U);H.remove()}F.forEach((E,U)=>{let G={x:40,y:N+7+U*20,fill:"#666",text:E,textMargin:K.boxTextMargin??5},B=x.drawText(q,G).node().getBoundingClientRect().width;if(B>d&&B>K.leftMargin-B)d=B}),N+=Math.max(20,F.length*20)})}J(vq,"drawActorLegend");var j=g().journey,D=0,sq=J(function(q,K,Q,N){let Z=g(),Y=Z.journey.titleColor,R=Z.journey.titleFontSize,H=Z.journey.titleFontFamily,W=Z.securityLevel,F;if(W==="sandbox")F=k("#i"+K);let E=W==="sandbox"?k(F.nodes()[0].contentDocument.body):k("body");v.init();let U=E.select("#"+K);x.initGraphics(U,K);let G=N.db.getTasks(),X=N.db.getDiagramTitle(),B=N.db.getActors();for(let w in T)delete T[w];let M=0;B.forEach((w)=>{T[w]={color:j.actorColours[M%j.actorColours.length],position:M},M++}),vq(U),D=j.leftMargin+d,v.insert(0,0,D,Object.keys(T).length*50),nq(U,G,0,K);let I=v.getBounds();if(X)U.append("text").text(X).attr("x",D).attr("font-size",R).attr("font-weight","bold").attr("y",25).attr("fill",Y).attr("font-family",H);let z=I.stopy-I.starty+2*j.diagramMarginY,L=D+I.stopx+2*j.diagramMarginX;Uq(U,z,L,j.useMaxWidth),U.append("line").attr("x1",D).attr("y1",j.height*4).attr("x2",L-D-4).attr("y2",j.height*4).attr("stroke-width",4).attr("stroke","black").attr("marker-end","url(#"+K+"-arrowhead)");let C=X?70:0;U.attr("viewBox",`${I.startx} -25 ${L} ${z+C}`),U.attr("preserveAspectRatio","xMinYMin meet"),U.attr("height",z+C+25)},"draw"),v={data:{startx:void 0,stopx:void 0,starty:void 0,stopy:void 0},verticalPos:0,sequenceItems:[],init:J(function(){this.sequenceItems=[],this.data={startx:void 0,stopx:void 0,starty:void 0,stopy:void 0},this.verticalPos=0},"init"),updateVal:J(function(q,K,Q,N){if(q[K]===void 0)q[K]=Q;else q[K]=N(Q,q[K])},"updateVal"),updateBounds:J(function(q,K,Q,N){let Z=g().journey,Y=this,R=0;function H(W){return J(function(E){R++;let U=Y.sequenceItems.length-R+1;if(Y.updateVal(E,"starty",K-U*Z.boxMargin,Math.min),Y.updateVal(E,"stopy",N+U*Z.boxMargin,Math.max),Y.updateVal(v.data,"startx",q-U*Z.boxMargin,Math.min),Y.updateVal(v.data,"stopx",Q+U*Z.boxMargin,Math.max),W!=="activation")Y.updateVal(E,"startx",q-U*Z.boxMargin,Math.min),Y.updateVal(E,"stopx",Q+U*Z.boxMargin,Math.max),Y.updateVal(v.data,"starty",K-U*Z.boxMargin,Math.min),Y.updateVal(v.data,"stopy",N+U*Z.boxMargin,Math.max)},"updateItemBounds")}J(H,"updateFn"),this.sequenceItems.forEach(H())},"updateBounds"),insert:J(function(q,K,Q,N){let Z=Math.min(q,Q),Y=Math.max(q,Q),R=Math.min(K,N),H=Math.max(K,N);this.updateVal(v.data,"startx",Z,Math.min),this.updateVal(v.data,"starty",R,Math.min),this.updateVal(v.data,"stopx",Y,Math.max),this.updateVal(v.data,"stopy",H,Math.max),this.updateBounds(Z,R,Y,H)},"insert"),bumpVerticalPos:J(function(q){this.verticalPos=this.verticalPos+q,this.data.stopy=this.verticalPos},"bumpVerticalPos"),getVerticalPos:J(function(){return this.verticalPos},"getVerticalPos"),getBounds:J(function(){return this.data},"getBounds")},s=j.sectionFills,Hq=j.sectionColours,nq=J(function(q,K,Q,N){let Z=g().journey,Y="",R=Z.height*2+Z.diagramMarginY,H=Q+R,W=0,F="#CCC",E="black",U=0;for(let[G,X]of K.entries()){if(Y!==X.section){F=s[W%s.length],U=W%s.length,E=Hq[W%Hq.length];let M=0,I=X.section;for(let L=G;L<K.length;L++)if(K[L].section==I)M=M+1;else break;let z={x:G*Z.taskMargin+G*Z.width+D,y:50,text:X.section,fill:F,num:U,colour:E,taskCount:M};x.drawSection(q,z,Z),Y=X.section,W++}let B=X.people.reduce((M,I)=>{if(T[I])M[I]=T[I];return M},{});X.x=G*Z.taskMargin+G*Z.width+D,X.y=H,X.width=Z.diagramMarginX,X.height=Z.diagramMarginY,X.colour=E,X.fill=F,X.num=U,X.actors=B,x.drawTask(q,X,Z,N),v.insert(X.x,X.y,X.x+X.width+Z.taskMargin,450)}},"drawTasks"),zq={setConf:cq,draw:sq},GK={parser:Dq,db:Bq,renderer:zq,styles:pq,init:J((q)=>{zq.setConf(q.journey),Bq.clear()},"init")};export{GK as diagram};
