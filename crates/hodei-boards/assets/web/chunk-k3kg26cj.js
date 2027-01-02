import{$c as w0}from"./chunk-ss0yv0z8.js";import{ed as b0}from"./chunk-ybgv8pkr.js";import{$d as P0,Td as M0,Ud as E0,Zd as A0,_d as j0,ae as F0,be as D0,ce as I0,de as V0,ee as RZ}from"./chunk-pj97qdeb.js";import{Ae as TZ,Be as uZ,Ce as gZ,De as hZ,Ee as G0,Fe as B0,Ge as W0,He as X0,Ie as L0,Je as H0,Ke as C0,Le as _Z,Me as pZ,Ne as O0,le as lZ,me as t,oe as K0,pe as q0,qe as U0,re as Y0,se as MZ,te as R0,ye as N0,ze as xZ}from"./chunk-1bcx34bp.js";import{lf as Y,nf as AZ,pf as qZ}from"./chunk-a5dj264s.js";import"./chunk-hfs3xrkp.js";var y0=AZ({"../../node_modules/.pnpm/dayjs@1.11.21/node_modules/dayjs/plugin/isoWeek.js"(Z,z){(function(J,Q){typeof Z=="object"&&typeof z<"u"?z.exports=Q():typeof define=="function"&&define.amd?define(Q):(J=typeof globalThis<"u"?globalThis:J||self).dayjs_plugin_isoWeek=Q()})(Z,function(){var J="day";return function(Q,U,O){var M=Y(function(g){return g.add(4-g.isoWeekday(),J)},"a"),P=U.prototype;P.isoWeekYear=function(){return M(this).year()},P.isoWeek=function(g){if(!this.$utils().u(g))return this.add(7*(g-this.isoWeek()),J);var F,h,f,l,c=M(this),k=(F=this.isoWeekYear(),h=this.$u,f=(h?O.utc:O)().year(F).startOf("year"),l=4-f.isoWeekday(),f.isoWeekday()>4&&(l+=7),f.add(l,J));return c.diff(k,"week")+1},P.isoWeekday=function(g){return this.$utils().u(g)?this.day()||7:this.day(this.day()%7?g:g-7)};var x=P.startOf;P.startOf=function(g,F){var h=this.$utils(),f=!!h.u(F)||F;return h.p(g)==="isoweek"?f?this.date(this.date()-(this.isoWeekday()-1)).startOf("day"):this.date(this.date()-1-(this.isoWeekday()-1)+7).endOf("day"):x.bind(this)(g,F)}}})}}),k0=AZ({"../../node_modules/.pnpm/dayjs@1.11.21/node_modules/dayjs/plugin/customParseFormat.js"(Z,z){(function(J,Q){typeof Z=="object"&&typeof z<"u"?z.exports=Q():typeof define=="function"&&define.amd?define(Q):(J=typeof globalThis<"u"?globalThis:J||self).dayjs_plugin_customParseFormat=Q()})(Z,function(){var J={LTS:"h:mm:ss A",LT:"h:mm A",L:"MM/DD/YYYY",LL:"MMMM D, YYYY",LLL:"MMMM D, YYYY h:mm A",LLLL:"dddd, MMMM D, YYYY h:mm A"},Q=/(\[[^[]*\])|([-_:/.,()\s]+)|(A|a|Q|YYYY|YY?|ww?|MM?M?M?|Do|DD?|hh?|HH?|mm?|ss?|S{1,3}|z|ZZ?)/g,U=/\d/,O=/\d\d/,M=/\d\d?/,P=/\d*[^-_:/,()\s\d]+/,x={},g=Y(function(H){return(H=+H)+(H>68?1900:2000)},"a"),F=Y(function(H){return function(b){this[H]=+b}},"f"),h=[/[+-]\d\d:?(\d\d)?|Z/,function(H){(this.zone||(this.zone={})).offset=function(b){if(!b)return 0;if(b==="Z")return 0;var p=b.match(/([+-]|\d\d)/g),T=60*p[1]+(+p[2]||0);return T===0?0:p[0]==="+"?-T:T}(H)}],f=Y(function(H){var b=x[H];return b&&(b.indexOf?b:b.s.concat(b.f))},"u"),l=Y(function(H,b){var p,T=x.meridiem;if(T){for(var n=1;n<=24;n+=1)if(H.indexOf(T(n,0,b))>-1){p=n>12;break}}else p=H===(b?"pm":"PM");return p},"d"),c={A:[P,function(H){this.afternoon=l(H,!1)}],a:[P,function(H){this.afternoon=l(H,!0)}],Q:[U,function(H){this.month=3*(H-1)+1}],S:[U,function(H){this.milliseconds=100*+H}],SS:[O,function(H){this.milliseconds=10*+H}],SSS:[/\d{3}/,function(H){this.milliseconds=+H}],s:[M,F("seconds")],ss:[M,F("seconds")],m:[M,F("minutes")],mm:[M,F("minutes")],H:[M,F("hours")],h:[M,F("hours")],HH:[M,F("hours")],hh:[M,F("hours")],D:[M,F("day")],DD:[O,F("day")],Do:[P,function(H){var b=x.ordinal,p=H.match(/\d+/);if(this.day=p[0],b)for(var T=1;T<=31;T+=1)b(T).replace(/\[|\]/g,"")===H&&(this.day=T)}],w:[M,F("week")],ww:[O,F("week")],M:[M,F("month")],MM:[O,F("month")],MMM:[P,function(H){var b=f("months"),p=(f("monthsShort")||b.map(function(T){return T.slice(0,3)})).indexOf(H)+1;if(p<1)throw Error();this.month=p%12||p}],MMMM:[P,function(H){var b=f("months").indexOf(H)+1;if(b<1)throw Error();this.month=b%12||b}],Y:[/[+-]?\d+/,F("year")],YY:[O,function(H){this.year=g(H)}],YYYY:[/\d{4}/,F("year")],Z:h,ZZ:h};function k(H){var b,p;b=H,p=x&&x.formats;for(var T=(H=b.replace(/(\[[^\]]+])|(LTS?|l{1,4}|L{1,4})/g,function(L,A,E){var C=E&&E.toUpperCase();return A||p[E]||J[E]||p[C].replace(/(\[[^\]]+])|(MMMM|MM|DD|dddd)/g,function(q,B,W){return B||W.slice(1)})})).match(Q),n=T.length,o=0;o<n;o+=1){var S=T[o],j=c[S],X=j&&j[0],v=j&&j[1];T[o]=v?{regex:X,parser:v}:S.replace(/^\[|\]$/g,"")}return function(L){for(var A={},E=0,C=0;E<n;E+=1){var q=T[E];if(typeof q=="string")C+=q.length;else{var{regex:B,parser:W}=q,G=L.slice(C),D=B.exec(G)[0];W.call(A,D),L=L.replace(D,"")}}return function(K){var I=K.afternoon;if(I!==void 0){var R=K.hours;I?R<12&&(K.hours+=12):R===12&&(K.hours=0),delete K.afternoon}}(A),A}}return Y(k,"l"),function(H,b,p){p.p.customParseFormat=!0,H&&H.parseTwoDigitYear&&(g=H.parseTwoDigitYear);var T=b.prototype,n=T.parse;T.parse=function(o){var{date:S,utc:j,args:X}=o;this.$u=j;var v=X[1];if(typeof v=="string"){var L=X[2]===!0,A=X[3]===!0,E=L||A,C=X[2];A&&(C=X[2]),x=this.$locale(),!L&&C&&(x=p.Ls[C]),this.$d=function(G,D,K,I){try{if(["x","X"].indexOf(D)>-1)return new Date((D==="X"?1000:1)*G);var R=k(D)(G),m=R.year,N=R.month,V=R.day,w=R.hours,y=R.minutes,$=R.seconds,u=R.milliseconds,_=R.zone,KZ=R.week,QZ=new Date,CZ=V||(m||N?1:QZ.getDate()),OZ=m||QZ.getFullYear(),UZ=0;m&&!N||(UZ=N>0?N-1:QZ.getMonth());var r,YZ=w||0,e=y||0,i=$||0,PZ=u||0;return _?new Date(Date.UTC(OZ,UZ,CZ,YZ,e,i,PZ+60*_.offset*1000)):K?new Date(Date.UTC(OZ,UZ,CZ,YZ,e,i,PZ)):(r=new Date(OZ,UZ,CZ,YZ,e,i,PZ),KZ&&(r=I(r).week(KZ).toDate()),r)}catch(FZ){return new Date("")}}(S,v,j,p),this.init(),C&&C!==!0&&(this.$L=this.locale(C).$L),E&&S!=this.format(v)&&(this.$d=new Date("")),x={}}else if(v instanceof Array)for(var q=v.length,B=1;B<=q;B+=1){X[1]=v[B-1];var W=p.apply(this,X);if(W.isValid()){this.$d=W.$d,this.$L=W.$L,this.init();break}B===q&&(this.$d=new Date(""))}else n.call(this,o)}}})}}),$0=AZ({"../../node_modules/.pnpm/dayjs@1.11.21/node_modules/dayjs/plugin/advancedFormat.js"(Z,z){(function(J,Q){typeof Z=="object"&&typeof z<"u"?z.exports=Q():typeof define=="function"&&define.amd?define(Q):(J=typeof globalThis<"u"?globalThis:J||self).dayjs_plugin_advancedFormat=Q()})(Z,function(){return function(J,Q){var U=Q.prototype,O=U.format;U.format=function(M){var P=this,x=this.$locale();if(!this.isValid())return O.bind(this)(M);var g=this.$utils(),F=(M||"YYYY-MM-DDTHH:mm:ssZ").replace(/\[([^\]]+)]|Q|wo|ww|w|WW|W|zzz|z|gggg|GGGG|Do|X|x|k{1,2}|S/g,function(h){switch(h){case"Q":return Math.ceil((P.$M+1)/3);case"Do":return x.ordinal(P.$D);case"gggg":return P.weekYear();case"GGGG":return P.isoWeekYear();case"wo":return x.ordinal(P.week(),"W");case"w":case"ww":return g.s(P.week(),h==="w"?1:2,"0");case"W":case"WW":return g.s(P.isoWeek(),h==="W"?1:2,"0");case"k":case"kk":return g.s(String(P.$H===0?24:P.$H),h==="k"?1:2,"0");case"X":return Math.floor(P.$d.getTime()/1000);case"x":return P.$d.getTime();case"z":return"["+P.offsetName()+"]";case"zzz":return"["+P.offsetName("long")+"]";default:return h}});return O.bind(this)(F)}}})}}),c0=AZ({"../../node_modules/.pnpm/dayjs@1.11.21/node_modules/dayjs/plugin/duration.js"(Z,z){(function(J,Q){typeof Z=="object"&&typeof z<"u"?z.exports=Q():typeof define=="function"&&define.amd?define(Q):(J=typeof globalThis<"u"?globalThis:J||self).dayjs_plugin_duration=Q()})(Z,function(){var J,Q,U=1000,O=60000,M=3600000,P=86400000,x=31536000000,g=2628000000,F=/^(-|\+)?P(?:([-+]?[0-9,.]*)Y)?(?:([-+]?[0-9,.]*)M)?(?:([-+]?[0-9,.]*)W)?(?:([-+]?[0-9,.]*)D)?(?:T(?:([-+]?[0-9,.]*)H)?(?:([-+]?[0-9,.]*)M)?(?:([-+]?[0-9,.]*)S)?)?$/,h=/\[([^\]]+)]|YYYY|YY|Y|M{1,2}|D{1,2}|H{1,2}|m{1,2}|s{1,2}|SSS/g,f={years:x,months:g,days:P,hours:M,minutes:O,seconds:U,milliseconds:1,weeks:604800000},l=Y(function(S){return S instanceof n},"c"),c=Y(function(S,j,X){return new n(S,X,j.$l)},"f"),k=Y(function(S){return Q.p(S)+"s"},"m"),H=Y(function(S){return S<0},"l"),b=Y(function(S){return H(S)?Math.ceil(S):Math.floor(S)},"$"),p=Y(function(S){return Math.abs(S)},"y"),T=Y(function(S,j){return S?H(S)?{negative:!0,format:""+p(S)+j}:{negative:!1,format:""+S+j}:{negative:!1,format:""}},"v"),n=function(){function S(X,v,L){var A=this;if(this.$d={},this.$l=L,X===void 0&&(this.$ms=0,this.parseFromMilliseconds()),v)return c(X*f[k(v)],this);if(typeof X=="number")return this.$ms=X,this.parseFromMilliseconds(),this;if(typeof X=="object")return Object.keys(X).forEach(function(q){A.$d[k(q)]=X[q]}),this.calMilliseconds(),this;if(typeof X=="string"){var E=X.match(F);if(E){var C=E.slice(2).map(function(q){return q!=null?Number(q):0});return this.$d.years=C[0],this.$d.months=C[1],this.$d.weeks=C[2],this.$d.days=C[3],this.$d.hours=C[4],this.$d.minutes=C[5],this.$d.seconds=C[6],this.calMilliseconds(),this}}return this}Y(S,"l");var j=S.prototype;return j.calMilliseconds=function(){var X=this;this.$ms=Object.keys(this.$d).reduce(function(v,L){return v+(X.$d[L]||0)*f[L]},0)},j.parseFromMilliseconds=function(){var X=this.$ms;this.$d.years=b(X/x),X%=x,this.$d.months=b(X/g),X%=g,this.$d.days=b(X/P),X%=P,this.$d.hours=b(X/M),X%=M,this.$d.minutes=b(X/O),X%=O,this.$d.seconds=b(X/U),X%=U,this.$d.milliseconds=X},j.toISOString=function(){var X=T(this.$d.years,"Y"),v=T(this.$d.months,"M"),L=+this.$d.days||0;this.$d.weeks&&(L+=7*this.$d.weeks);var A=T(L,"D"),E=T(this.$d.hours,"H"),C=T(this.$d.minutes,"M"),q=this.$d.seconds||0;this.$d.milliseconds&&(q+=this.$d.milliseconds/1000,q=Math.round(1000*q)/1000);var B=T(q,"S"),W=X.negative||v.negative||A.negative||E.negative||C.negative||B.negative,G=E.format||C.format||B.format?"T":"",D=(W?"-":"")+"P"+X.format+v.format+A.format+G+E.format+C.format+B.format;return D==="P"||D==="-P"?"P0D":D},j.toJSON=function(){return this.toISOString()},j.format=function(X){var v=X||"YYYY-MM-DDTHH:mm:ss",L={Y:this.$d.years,YY:Q.s(this.$d.years,2,"0"),YYYY:Q.s(this.$d.years,4,"0"),M:this.$d.months,MM:Q.s(this.$d.months,2,"0"),D:this.$d.days,DD:Q.s(this.$d.days,2,"0"),H:this.$d.hours,HH:Q.s(this.$d.hours,2,"0"),m:this.$d.minutes,mm:Q.s(this.$d.minutes,2,"0"),s:this.$d.seconds,ss:Q.s(this.$d.seconds,2,"0"),SSS:Q.s(this.$d.milliseconds,3,"0")};return v.replace(h,function(A,E){return E||String(L[A])})},j.as=function(X){return this.$ms/f[k(X)]},j.get=function(X){var v=this.$ms,L=k(X);return L==="milliseconds"?v%=1000:v=L==="weeks"?b(v/f[L]):this.$d[L],v||0},j.add=function(X,v,L){var A;return A=v?X*f[k(v)]:l(X)?X.$ms:c(X,this).$ms,c(this.$ms+A*(L?-1:1),this)},j.subtract=function(X,v){return this.add(X,v,!0)},j.locale=function(X){var v=this.clone();return v.$l=X,v},j.clone=function(){return c(this.$ms,this)},j.humanize=function(X){return J().add(this.$ms,"ms").locale(this.$l).fromNow(!X)},j.valueOf=function(){return this.asMilliseconds()},j.milliseconds=function(){return this.get("milliseconds")},j.asMilliseconds=function(){return this.as("milliseconds")},j.seconds=function(){return this.get("seconds")},j.asSeconds=function(){return this.as("seconds")},j.minutes=function(){return this.get("minutes")},j.asMinutes=function(){return this.as("minutes")},j.hours=function(){return this.get("hours")},j.asHours=function(){return this.as("hours")},j.days=function(){return this.get("days")},j.asDays=function(){return this.as("days")},j.weeks=function(){return this.get("weeks")},j.asWeeks=function(){return this.as("weeks")},j.months=function(){return this.get("months")},j.asMonths=function(){return this.as("months")},j.years=function(){return this.get("years")},j.asYears=function(){return this.as("years")},S}(),o=Y(function(S,j,X){return S.add(j.years()*X,"y").add(j.months()*X,"M").add(j.days()*X,"d").add(j.hours()*X,"h").add(j.minutes()*X,"m").add(j.seconds()*X,"s").add(j.milliseconds()*X,"ms")},"p");return function(S,j,X){J=X,Q=X().$utils(),X.duration=function(A,E){var C=X.locale();return c(A,{$l:C},E)},X.isDuration=l;var v=j.prototype.add,L=j.prototype.subtract;j.prototype.add=function(A,E){return l(A)?o(this,A,1):v.bind(this)(A,E)},j.prototype.subtract=function(A,E){return l(A)?o(this,A,-1):L.bind(this)(A,E)}}})}}),yZ=function(){var Z=Y(function(C,q,B,W){for(B=B||{},W=C.length;W--;B[C[W]]=q);return B},"o"),z=[6,8,10,12,13,14,15,16,17,18,20,21,22,23,24,25,26,27,28,29,30,31,33,35,36,38,40],J=[1,26],Q=[1,27],U=[1,28],O=[1,29],M=[1,30],P=[1,31],x=[1,32],g=[1,33],F=[1,34],h=[1,9],f=[1,10],l=[1,11],c=[1,12],k=[1,13],H=[1,14],b=[1,15],p=[1,16],T=[1,19],n=[1,20],o=[1,21],S=[1,22],j=[1,23],X=[1,25],v=[1,35],L={trace:Y(function(){},"trace"),yy:{},symbols_:{error:2,start:3,gantt:4,document:5,EOF:6,line:7,SPACE:8,statement:9,NL:10,weekday:11,weekday_monday:12,weekday_tuesday:13,weekday_wednesday:14,weekday_thursday:15,weekday_friday:16,weekday_saturday:17,weekday_sunday:18,weekend:19,weekend_friday:20,weekend_saturday:21,dateFormat:22,inclusiveEndDates:23,topAxis:24,axisFormat:25,tickInterval:26,excludes:27,includes:28,todayMarker:29,title:30,acc_title:31,acc_title_value:32,acc_descr:33,acc_descr_value:34,acc_descr_multiline_value:35,section:36,clickStatement:37,taskTxt:38,taskData:39,click:40,callbackname:41,callbackargs:42,href:43,clickStatementDebug:44,$accept:0,$end:1},terminals_:{2:"error",4:"gantt",6:"EOF",8:"SPACE",10:"NL",12:"weekday_monday",13:"weekday_tuesday",14:"weekday_wednesday",15:"weekday_thursday",16:"weekday_friday",17:"weekday_saturday",18:"weekday_sunday",20:"weekend_friday",21:"weekend_saturday",22:"dateFormat",23:"inclusiveEndDates",24:"topAxis",25:"axisFormat",26:"tickInterval",27:"excludes",28:"includes",29:"todayMarker",30:"title",31:"acc_title",32:"acc_title_value",33:"acc_descr",34:"acc_descr_value",35:"acc_descr_multiline_value",36:"section",38:"taskTxt",39:"taskData",40:"click",41:"callbackname",42:"callbackargs",43:"href"},productions_:[0,[3,3],[5,0],[5,2],[7,2],[7,1],[7,1],[7,1],[11,1],[11,1],[11,1],[11,1],[11,1],[11,1],[11,1],[19,1],[19,1],[9,1],[9,1],[9,1],[9,1],[9,1],[9,1],[9,1],[9,1],[9,1],[9,1],[9,1],[9,2],[9,2],[9,1],[9,1],[9,1],[9,2],[37,2],[37,3],[37,3],[37,4],[37,3],[37,4],[37,2],[44,2],[44,3],[44,3],[44,4],[44,3],[44,4],[44,2]],performAction:Y(function(q,B,W,G,D,K,I){var R=K.length-1;switch(D){case 1:return K[R-1];case 2:this.$=[];break;case 3:K[R-1].push(K[R]),this.$=K[R-1];break;case 4:case 5:this.$=K[R];break;case 6:case 7:this.$=[];break;case 8:G.setWeekday("monday");break;case 9:G.setWeekday("tuesday");break;case 10:G.setWeekday("wednesday");break;case 11:G.setWeekday("thursday");break;case 12:G.setWeekday("friday");break;case 13:G.setWeekday("saturday");break;case 14:G.setWeekday("sunday");break;case 15:G.setWeekend("friday");break;case 16:G.setWeekend("saturday");break;case 17:G.setDateFormat(K[R].substr(11)),this.$=K[R].substr(11);break;case 18:G.enableInclusiveEndDates(),this.$=K[R].substr(18);break;case 19:G.TopAxis(),this.$=K[R].substr(8);break;case 20:G.setAxisFormat(K[R].substr(11)),this.$=K[R].substr(11);break;case 21:G.setTickInterval(K[R].substr(13)),this.$=K[R].substr(13);break;case 22:G.setExcludes(K[R].substr(9)),this.$=K[R].substr(9);break;case 23:G.setIncludes(K[R].substr(9)),this.$=K[R].substr(9);break;case 24:G.setTodayMarker(K[R].substr(12)),this.$=K[R].substr(12);break;case 27:G.setDiagramTitle(K[R].substr(6)),this.$=K[R].substr(6);break;case 28:this.$=K[R].trim(),G.setAccTitle(this.$);break;case 29:case 30:this.$=K[R].trim(),G.setAccDescription(this.$);break;case 31:G.addSection(K[R].substr(8)),this.$=K[R].substr(8);break;case 33:G.addTask(K[R-1],K[R]),this.$="task";break;case 34:this.$=K[R-1],G.setClickEvent(K[R-1],K[R],null);break;case 35:this.$=K[R-2],G.setClickEvent(K[R-2],K[R-1],K[R]);break;case 36:this.$=K[R-2],G.setClickEvent(K[R-2],K[R-1],null),G.setLink(K[R-2],K[R]);break;case 37:this.$=K[R-3],G.setClickEvent(K[R-3],K[R-2],K[R-1]),G.setLink(K[R-3],K[R]);break;case 38:this.$=K[R-2],G.setClickEvent(K[R-2],K[R],null),G.setLink(K[R-2],K[R-1]);break;case 39:this.$=K[R-3],G.setClickEvent(K[R-3],K[R-1],K[R]),G.setLink(K[R-3],K[R-2]);break;case 40:this.$=K[R-1],G.setLink(K[R-1],K[R]);break;case 41:case 47:this.$=K[R-1]+" "+K[R];break;case 42:case 43:case 45:this.$=K[R-2]+" "+K[R-1]+" "+K[R];break;case 44:case 46:this.$=K[R-3]+" "+K[R-2]+" "+K[R-1]+" "+K[R];break}},"anonymous"),table:[{3:1,4:[1,2]},{1:[3]},Z(z,[2,2],{5:3}),{6:[1,4],7:5,8:[1,6],9:7,10:[1,8],11:17,12:J,13:Q,14:U,15:O,16:M,17:P,18:x,19:18,20:g,21:F,22:h,23:f,24:l,25:c,26:k,27:H,28:b,29:p,30:T,31:n,33:o,35:S,36:j,37:24,38:X,40:v},Z(z,[2,7],{1:[2,1]}),Z(z,[2,3]),{9:36,11:17,12:J,13:Q,14:U,15:O,16:M,17:P,18:x,19:18,20:g,21:F,22:h,23:f,24:l,25:c,26:k,27:H,28:b,29:p,30:T,31:n,33:o,35:S,36:j,37:24,38:X,40:v},Z(z,[2,5]),Z(z,[2,6]),Z(z,[2,17]),Z(z,[2,18]),Z(z,[2,19]),Z(z,[2,20]),Z(z,[2,21]),Z(z,[2,22]),Z(z,[2,23]),Z(z,[2,24]),Z(z,[2,25]),Z(z,[2,26]),Z(z,[2,27]),{32:[1,37]},{34:[1,38]},Z(z,[2,30]),Z(z,[2,31]),Z(z,[2,32]),{39:[1,39]},Z(z,[2,8]),Z(z,[2,9]),Z(z,[2,10]),Z(z,[2,11]),Z(z,[2,12]),Z(z,[2,13]),Z(z,[2,14]),Z(z,[2,15]),Z(z,[2,16]),{41:[1,40],43:[1,41]},Z(z,[2,4]),Z(z,[2,28]),Z(z,[2,29]),Z(z,[2,33]),Z(z,[2,34],{42:[1,42],43:[1,43]}),Z(z,[2,40],{41:[1,44]}),Z(z,[2,35],{43:[1,45]}),Z(z,[2,36]),Z(z,[2,38],{42:[1,46]}),Z(z,[2,37]),Z(z,[2,39])],defaultActions:{},parseError:Y(function(q,B){if(B.recoverable)this.trace(q);else{var W=Error(q);throw W.hash=B,W}},"parseError"),parse:Y(function(q){var B=this,W=[0],G=[],D=[null],K=[],I=this.table,R="",m=0,N=0,V=0,w=2,y=1,$=K.slice.call(arguments,1),u=Object.create(this.lexer),_={yy:{}};for(var KZ in this.yy)if(Object.prototype.hasOwnProperty.call(this.yy,KZ))_.yy[KZ]=this.yy[KZ];if(u.setInput(q,_.yy),_.yy.lexer=u,_.yy.parser=this,typeof u.yylloc>"u")u.yylloc={};var QZ=u.yylloc;K.push(QZ);var CZ=u.options&&u.options.ranges;if(typeof _.yy.parseError==="function")this.parseError=_.yy.parseError;else this.parseError=Object.getPrototypeOf(this).parseError;function OZ(s){W.length=W.length-2*s,D.length=D.length-s,K.length=K.length-s}Y(OZ,"popStack");function UZ(){var s=G.pop()||u.lex()||y;if(typeof s!=="number"){if(s instanceof Array)G=s,s=G.pop();s=B.symbols_[s]||s}return s}Y(UZ,"lex");var r,YZ,e,i,PZ,FZ,GZ={},DZ,zZ,Z0,IZ;while(!0){if(e=W[W.length-1],this.defaultActions[e])i=this.defaultActions[e];else{if(r===null||typeof r>"u")r=UZ();i=I[e]&&I[e][r]}if(typeof i>"u"||!i.length||!i[0]){var SZ="";IZ=[];for(DZ in I[e])if(this.terminals_[DZ]&&DZ>w)IZ.push("'"+this.terminals_[DZ]+"'");if(u.showPosition)SZ="Parse error on line "+(m+1)+`:
`+u.showPosition()+`
Expecting `+IZ.join(", ")+", got '"+(this.terminals_[r]||r)+"'";else SZ="Parse error on line "+(m+1)+": Unexpected "+(r==y?"end of input":"'"+(this.terminals_[r]||r)+"'");this.parseError(SZ,{text:u.match,token:this.terminals_[r]||r,line:u.yylineno,loc:QZ,expected:IZ})}if(i[0]instanceof Array&&i.length>1)throw Error("Parse Error: multiple actions possible at state: "+e+", token: "+r);switch(i[0]){case 1:if(W.push(r),D.push(u.yytext),K.push(u.yylloc),W.push(i[1]),r=null,!YZ){if(N=u.yyleng,R=u.yytext,m=u.yylineno,QZ=u.yylloc,V>0)V--}else r=YZ,YZ=null;break;case 2:if(zZ=this.productions_[i[1]][1],GZ.$=D[D.length-zZ],GZ._$={first_line:K[K.length-(zZ||1)].first_line,last_line:K[K.length-1].last_line,first_column:K[K.length-(zZ||1)].first_column,last_column:K[K.length-1].last_column},CZ)GZ._$.range=[K[K.length-(zZ||1)].range[0],K[K.length-1].range[1]];if(FZ=this.performAction.apply(GZ,[R,N,m,_.yy,i[1],D,K].concat($)),typeof FZ<"u")return FZ;if(zZ)W=W.slice(0,-1*zZ*2),D=D.slice(0,-1*zZ),K=K.slice(0,-1*zZ);W.push(this.productions_[i[1]][0]),D.push(GZ.$),K.push(GZ._$),Z0=I[W[W.length-2]][W[W.length-1]],W.push(Z0);break;case 3:return!0}}return!0},"parse")},A=function(){var C={EOF:1,parseError:Y(function(B,W){if(this.yy.parser)this.yy.parser.parseError(B,W);else throw Error(B)},"parseError"),setInput:Y(function(q,B){if(this.yy=B||this.yy||{},this._input=q,this._more=this._backtrack=this.done=!1,this.yylineno=this.yyleng=0,this.yytext=this.matched=this.match="",this.conditionStack=["INITIAL"],this.yylloc={first_line:1,first_column:0,last_line:1,last_column:0},this.options.ranges)this.yylloc.range=[0,0];return this.offset=0,this},"setInput"),input:Y(function(){var q=this._input[0];this.yytext+=q,this.yyleng++,this.offset++,this.match+=q,this.matched+=q;var B=q.match(/(?:\r\n?|\n).*/g);if(B)this.yylineno++,this.yylloc.last_line++;else this.yylloc.last_column++;if(this.options.ranges)this.yylloc.range[1]++;return this._input=this._input.slice(1),q},"input"),unput:Y(function(q){var B=q.length,W=q.split(/(?:\r\n?|\n)/g);this._input=q+this._input,this.yytext=this.yytext.substr(0,this.yytext.length-B),this.offset-=B;var G=this.match.split(/(?:\r\n?|\n)/g);if(this.match=this.match.substr(0,this.match.length-1),this.matched=this.matched.substr(0,this.matched.length-1),W.length-1)this.yylineno-=W.length-1;var D=this.yylloc.range;if(this.yylloc={first_line:this.yylloc.first_line,last_line:this.yylineno+1,first_column:this.yylloc.first_column,last_column:W?(W.length===G.length?this.yylloc.first_column:0)+G[G.length-W.length].length-W[0].length:this.yylloc.first_column-B},this.options.ranges)this.yylloc.range=[D[0],D[0]+this.yyleng-B];return this.yyleng=this.yytext.length,this},"unput"),more:Y(function(){return this._more=!0,this},"more"),reject:Y(function(){if(this.options.backtrack_lexer)this._backtrack=!0;else return this.parseError("Lexical error on line "+(this.yylineno+1)+`. You can only invoke reject() in the lexer when the lexer is of the backtracking persuasion (options.backtrack_lexer = true).
`+this.showPosition(),{text:"",token:null,line:this.yylineno});return this},"reject"),less:Y(function(q){this.unput(this.match.slice(q))},"less"),pastInput:Y(function(){var q=this.matched.substr(0,this.matched.length-this.match.length);return(q.length>20?"...":"")+q.substr(-20).replace(/\n/g,"")},"pastInput"),upcomingInput:Y(function(){var q=this.match;if(q.length<20)q+=this._input.substr(0,20-q.length);return(q.substr(0,20)+(q.length>20?"...":"")).replace(/\n/g,"")},"upcomingInput"),showPosition:Y(function(){var q=this.pastInput(),B=Array(q.length+1).join("-");return q+this.upcomingInput()+`
`+B+"^"},"showPosition"),test_match:Y(function(q,B){var W,G,D;if(this.options.backtrack_lexer){if(D={yylineno:this.yylineno,yylloc:{first_line:this.yylloc.first_line,last_line:this.last_line,first_column:this.yylloc.first_column,last_column:this.yylloc.last_column},yytext:this.yytext,match:this.match,matches:this.matches,matched:this.matched,yyleng:this.yyleng,offset:this.offset,_more:this._more,_input:this._input,yy:this.yy,conditionStack:this.conditionStack.slice(0),done:this.done},this.options.ranges)D.yylloc.range=this.yylloc.range.slice(0)}if(G=q[0].match(/(?:\r\n?|\n).*/g),G)this.yylineno+=G.length;if(this.yylloc={first_line:this.yylloc.last_line,last_line:this.yylineno+1,first_column:this.yylloc.last_column,last_column:G?G[G.length-1].length-G[G.length-1].match(/\r?\n?/)[0].length:this.yylloc.last_column+q[0].length},this.yytext+=q[0],this.match+=q[0],this.matches=q,this.yyleng=this.yytext.length,this.options.ranges)this.yylloc.range=[this.offset,this.offset+=this.yyleng];if(this._more=!1,this._backtrack=!1,this._input=this._input.slice(q[0].length),this.matched+=q[0],W=this.performAction.call(this,this.yy,this,B,this.conditionStack[this.conditionStack.length-1]),this.done&&this._input)this.done=!1;if(W)return W;else if(this._backtrack){for(var K in D)this[K]=D[K];return!1}return!1},"test_match"),next:Y(function(){if(this.done)return this.EOF;if(!this._input)this.done=!0;var q,B,W,G;if(!this._more)this.yytext="",this.match="";var D=this._currentRules();for(var K=0;K<D.length;K++)if(W=this._input.match(this.rules[D[K]]),W&&(!B||W[0].length>B[0].length)){if(B=W,G=K,this.options.backtrack_lexer)if(q=this.test_match(W,D[K]),q!==!1)return q;else if(this._backtrack){B=!1;continue}else return!1;else if(!this.options.flex)break}if(B){if(q=this.test_match(B,D[G]),q!==!1)return q;return!1}if(this._input==="")return this.EOF;else return this.parseError("Lexical error on line "+(this.yylineno+1)+`. Unrecognized text.
`+this.showPosition(),{text:"",token:null,line:this.yylineno})},"next"),lex:Y(function(){var B=this.next();if(B)return B;else return this.lex()},"lex"),begin:Y(function(B){this.conditionStack.push(B)},"begin"),popState:Y(function(){var B=this.conditionStack.length-1;if(B>0)return this.conditionStack.pop();else return this.conditionStack[0]},"popState"),_currentRules:Y(function(){if(this.conditionStack.length&&this.conditionStack[this.conditionStack.length-1])return this.conditions[this.conditionStack[this.conditionStack.length-1]].rules;else return this.conditions.INITIAL.rules},"_currentRules"),topState:Y(function(B){if(B=this.conditionStack.length-1-Math.abs(B||0),B>=0)return this.conditionStack[B];else return"INITIAL"},"topState"),pushState:Y(function(B){this.begin(B)},"pushState"),stateStackSize:Y(function(){return this.conditionStack.length},"stateStackSize"),options:{"case-insensitive":!0},performAction:Y(function(B,W,G,D){var K=D;switch(G){case 0:return this.begin("open_directive"),"open_directive";break;case 1:return this.begin("acc_title"),31;break;case 2:return this.popState(),"acc_title_value";break;case 3:return this.begin("acc_descr"),33;break;case 4:return this.popState(),"acc_descr_value";break;case 5:this.begin("acc_descr_multiline");break;case 6:this.popState();break;case 7:return"acc_descr_multiline_value";case 8:break;case 9:break;case 10:break;case 11:return 10;case 12:break;case 13:break;case 14:this.begin("href");break;case 15:this.popState();break;case 16:return 43;case 17:this.begin("callbackname");break;case 18:this.popState();break;case 19:this.popState(),this.begin("callbackargs");break;case 20:return 41;case 21:this.popState();break;case 22:return 42;case 23:this.begin("click");break;case 24:this.popState();break;case 25:return 40;case 26:return 4;case 27:return 22;case 28:return 23;case 29:return 24;case 30:return 25;case 31:return 26;case 32:return 28;case 33:return 27;case 34:return 29;case 35:return 12;case 36:return 13;case 37:return 14;case 38:return 15;case 39:return 16;case 40:return 17;case 41:return 18;case 42:return 20;case 43:return 21;case 44:return"date";case 45:return 30;case 46:return"accDescription";case 47:return 36;case 48:return 38;case 49:return 39;case 50:return":";case 51:return 6;case 52:return"INVALID"}},"anonymous"),rules:[/^(?:%%\{)/i,/^(?:accTitle\s*:\s*)/i,/^(?:(?!\n||)*[^\n]*)/i,/^(?:accDescr\s*:\s*)/i,/^(?:(?!\n||)*[^\n]*)/i,/^(?:accDescr\s*\{\s*)/i,/^(?:[\}])/i,/^(?:[^\}]*)/i,/^(?:%%(?!\{)*[^\n]*)/i,/^(?:[^\}]%%*[^\n]*)/i,/^(?:%%*[^\n]*[\n]*)/i,/^(?:[\n]+)/i,/^(?:\s+)/i,/^(?:%[^\n]*)/i,/^(?:href[\s]+["])/i,/^(?:["])/i,/^(?:[^"]*)/i,/^(?:call[\s]+)/i,/^(?:\([\s]*\))/i,/^(?:\()/i,/^(?:[^(]*)/i,/^(?:\))/i,/^(?:[^)]*)/i,/^(?:click[\s]+)/i,/^(?:[\s\n])/i,/^(?:[^\s\n]*)/i,/^(?:gantt\b)/i,/^(?:dateFormat\s[^#\n;]+)/i,/^(?:inclusiveEndDates\b)/i,/^(?:topAxis\b)/i,/^(?:axisFormat\s[^#\n;]+)/i,/^(?:tickInterval\s[^#\n;]+)/i,/^(?:includes\s[^#\n;]+)/i,/^(?:excludes\s[^#\n;]+)/i,/^(?:todayMarker\s[^\n;]+)/i,/^(?:weekday\s+monday\b)/i,/^(?:weekday\s+tuesday\b)/i,/^(?:weekday\s+wednesday\b)/i,/^(?:weekday\s+thursday\b)/i,/^(?:weekday\s+friday\b)/i,/^(?:weekday\s+saturday\b)/i,/^(?:weekday\s+sunday\b)/i,/^(?:weekend\s+friday\b)/i,/^(?:weekend\s+saturday\b)/i,/^(?:\d\d\d\d-\d\d-\d\d\b)/i,/^(?:title\s[^\n]+)/i,/^(?:accDescription\s[^#\n;]+)/i,/^(?:section\s[^\n]+)/i,/^(?:[^:\n]+)/i,/^(?::[^#\n;]+)/i,/^(?::)/i,/^(?:$)/i,/^(?:.)/i],conditions:{acc_descr_multiline:{rules:[6,7],inclusive:!1},acc_descr:{rules:[4],inclusive:!1},acc_title:{rules:[2],inclusive:!1},callbackargs:{rules:[21,22],inclusive:!1},callbackname:{rules:[18,19,20],inclusive:!1},href:{rules:[15,16],inclusive:!1},click:{rules:[24,25],inclusive:!1},INITIAL:{rules:[0,1,3,5,8,9,10,11,12,13,14,17,23,26,27,28,29,30,31,32,33,34,35,36,37,38,39,40,41,42,43,44,45,46,47,48,49,50,51,52],inclusive:!0}}};return C}();L.lexer=A;function E(){this.yy={}}return Y(E,"Parser"),E.prototype=L,L.Parser=E,new E}();yZ.parser=yZ;var l0=yZ,m0=qZ(b0(),1),a=qZ(lZ(),1),r0=qZ(y0(),1),o0=qZ(k0(),1),d0=qZ($0(),1);a.default.extend(r0.default);a.default.extend(o0.default);a.default.extend(d0.default);var Q0={friday:5,saturday:6},ZZ="",mZ="",rZ=void 0,oZ="",XZ=[],LZ=[],dZ=new Map,nZ=[],wZ=[],HZ="",iZ="",v0=["active","done","crit","milestone","vert"],sZ=[],BZ="",jZ=!1,aZ=!1,eZ="sunday",vZ="saturday",kZ=0,n0=Y(function(){nZ=[],wZ=[],HZ="",sZ=[],VZ=0,cZ=void 0,bZ=void 0,d=[],ZZ="",mZ="",iZ="",rZ=void 0,oZ="",XZ=[],LZ=[],jZ=!1,aZ=!1,kZ=0,dZ=new Map,BZ="",A0(),eZ="sunday",vZ="saturday"},"clear"),i0=Y(function(Z){BZ=Z},"setDiagramId"),s0=Y(function(Z){mZ=Z},"setAxisFormat"),a0=Y(function(){return mZ},"getAxisFormat"),e0=Y(function(Z){rZ=Z},"setTickInterval"),t0=Y(function(){return rZ},"getTickInterval"),ZQ=Y(function(Z){oZ=Z},"setTodayMarker"),QQ=Y(function(){return oZ},"getTodayMarker"),zQ=Y(function(Z){ZZ=Z},"setDateFormat"),JQ=Y(function(){jZ=!0},"enableInclusiveEndDates"),KQ=Y(function(){return jZ},"endDatesAreInclusive"),qQ=Y(function(){aZ=!0},"enableTopAxis"),UQ=Y(function(){return aZ},"topAxisEnabled"),YQ=Y(function(Z){iZ=Z},"setDisplayMode"),RQ=Y(function(){return iZ},"getDisplayMode"),NQ=Y(function(){return ZZ},"getDateFormat"),S0=Y((Z,z)=>{let J=z.toLowerCase().split(/[\s,]+/).filter((Q)=>Q!=="");return[...new Set([...Z,...J])]},"mergeTokens"),GQ=Y(function(Z){XZ=S0(XZ,Z)},"setIncludes"),BQ=Y(function(){return XZ},"getIncludes"),WQ=Y(function(Z){LZ=S0(LZ,Z)},"setExcludes"),XQ=Y(function(){return LZ},"getExcludes"),LQ=Y(function(){return dZ},"getLinks"),HQ=Y(function(Z){HZ=Z,nZ.push(Z)},"addSection"),CQ=Y(function(){return nZ},"getSections"),OQ=Y(function(){let Z=z0(),z=10,J=0;while(!Z&&J<z)Z=z0(),J++;return wZ=d,wZ},"getTasks"),f0=Y(function(Z,z,J,Q){let U=Z.format(z.trim()),O=Z.format("YYYY-MM-DD");if(Q.includes(U)||Q.includes(O))return!1;if(J.includes("weekends")&&(Z.isoWeekday()===Q0[vZ]||Z.isoWeekday()===Q0[vZ]+1))return!0;if(J.includes(Z.format("dddd").toLowerCase()))return!0;return J.includes(U)||J.includes(O)},"isInvalidDate"),MQ=Y(function(Z){eZ=Z},"setWeekday"),EQ=Y(function(){return eZ},"getWeekday"),AQ=Y(function(Z){vZ=Z},"setWeekend"),x0=Y(function(Z,z,J,Q){if(!J.length||Z.manualEndTime)return;let U;if(Z.startTime instanceof Date)U=(0,a.default)(Z.startTime);else U=(0,a.default)(Z.startTime,z,!0);U=U.add(1,"d");let O;if(Z.endTime instanceof Date)O=(0,a.default)(Z.endTime);else O=(0,a.default)(Z.endTime,z,!0);let[M,P]=jQ(U,O,z,J,Q);Z.endTime=M.toDate(),Z.renderEndTime=P},"checkTaskDates"),jQ=Y(function(Z,z,J,Q,U){let O=!1,M=null,P=z.add(1e4,"d");while(Z<=z){if(!O)M=z.toDate();if(O=f0(Z,J,Q,U),O){if(z=z.add(1,"d"),z>P)throw Error("Failed to find a valid date that was not excluded by `excludes` after 10,000 iterations.")}Z=Z.add(1,"d")}return[z,M]},"fixTaskDates"),T0=Y(function(Z,z){t.warn(`Gantt: the "${Z}" statement references unknown task id(s): ${z.join(", ")}. Make sure the referenced tasks exist and declare an id. Milestones need both an id and a duration, e.g. "Milestone :milestone, m1, 2023-01-01, 0d".`)},"warnAboutUnknownTaskIds"),$Z=Y(function(Z,z,J){if(J=J.trim(),Y((P)=>{let x=P.trim();return x==="x"||x==="X"},"isTimestampFormat")(z)&&/^\d+$/.test(J))return new Date(Number(J));let O=/^after\s+(?<ids>[\d\w- ]+)/.exec(J);if(O!==null){let P=null,x=[],g=O.groups.ids.split(" ").filter((h)=>h!=="");for(let h of g){let f=NZ(h);if(f===void 0){x.push(h);continue}if(!P||f.endTime>P.endTime)P=f}if(x.length>0)T0("after",x);if(P)return P.endTime;let F=new Date;return F.setHours(0,0,0,0),F}let M=(0,a.default)(J,z.trim(),!0);if(M.isValid())return M.toDate();else{t.debug("Invalid date:"+J),t.debug("With date format:"+z.trim());let P=new Date(J);if(P===void 0||isNaN(P.getTime())||P.getFullYear()<-1e4||P.getFullYear()>1e4)throw Error("Invalid date:"+J);return P}},"getStartDate"),u0=Y(function(Z){let z=/^(\d+(?:\.\d+)?)([Mdhmswy]|ms)$/.exec(Z.trim());if(z!==null)return[Number.parseFloat(z[1]),z[2]];return[NaN,"ms"]},"parseDuration"),g0=Y(function(Z,z,J,Q=!1){J=J.trim();let O=/^until\s+(?<ids>[\d\w- ]+)/.exec(J);if(O!==null){let F=null,h=[],f=O.groups.ids.split(" ").filter((c)=>c!=="");for(let c of f){let k=NZ(c);if(k===void 0){h.push(c);continue}if(!F||k.startTime<F.startTime)F=k}if(h.length>0)T0("until",h);if(F)return F.startTime;let l=new Date;return l.setHours(0,0,0,0),l}let M=(0,a.default)(J,z.trim(),!0);if(M.isValid()){if(Q)M=M.add(1,"d");return M.toDate()}let P=(0,a.default)(Z),[x,g]=u0(J);if(Number.isNaN(x))t.warn(`Gantt: "${J}" is neither a valid date for the "${z.trim()}" date format nor a valid duration (e.g. "3d"), so it is ignored and the task gets a zero duration. Milestones need a duration too, e.g. "Milestone :milestone, m1, 2023-01-01, 0d".`);else{let F=P.add(x,g);if(F.isValid())P=F}return P.toDate()},"getEndDate"),VZ=0,WZ=Y(function(Z){if(Z===void 0)return VZ=VZ+1,"task"+VZ;return Z},"parseId"),PQ=Y(function(Z,z){let J;if(z.substr(0,1)===":")J=z.substr(1,z.length);else J=z;let Q=J.split(","),U={};tZ(Q,U,v0);for(let M=0;M<Q.length;M++)Q[M]=Q[M].trim();let O="";switch(Q.length){case 1:U.id=WZ(),U.startTime=Z.endTime,O=Q[0];break;case 2:U.id=WZ(),U.startTime=$Z(void 0,ZZ,Q[0]),O=Q[1];break;case 3:U.id=WZ(Q[0]),U.startTime=$Z(void 0,ZZ,Q[1]),O=Q[2];break;default:}if(O)U.endTime=g0(U.startTime,ZZ,O,jZ),U.manualEndTime=(0,a.default)(O,"YYYY-MM-DD",!0).isValid(),x0(U,ZZ,LZ,XZ);return U},"compileData"),FQ=Y(function(Z,z){let J;if(z.substr(0,1)===":")J=z.substr(1,z.length);else J=z;let Q=J.split(","),U={};tZ(Q,U,v0);for(let O=0;O<Q.length;O++)Q[O]=Q[O].trim();switch(Q.length){case 1:U.id=WZ(),U.startTime={type:"prevTaskEnd",id:Z},U.endTime={data:Q[0]};break;case 2:U.id=WZ(),U.startTime={type:"getStartDate",startData:Q[0]},U.endTime={data:Q[1]};break;case 3:U.id=WZ(Q[0]),U.startTime={type:"getStartDate",startData:Q[1]},U.endTime={data:Q[2]};break;default:}return U},"parseData"),cZ,bZ,d=[],h0={},DQ=Y(function(Z,z){let J={section:HZ,type:HZ,processed:!1,manualEndTime:!1,renderEndTime:null,raw:{data:z},task:Z,classes:[]},Q=FQ(bZ,z);if(J.raw.startTime=Q.startTime,J.raw.endTime=Q.endTime,J.id=Q.id,J.prevTaskId=bZ,J.active=Q.active,J.done=Q.done,J.crit=Q.crit,J.milestone=Q.milestone,J.vert=Q.vert,J.vert)J.order=-1;else J.order=kZ,kZ++;let U=d.push(J);bZ=J.id,h0[J.id]=U-1},"addTask"),NZ=Y(function(Z){let z=h0[Z];return d[z]},"findTaskById"),IQ=Y(function(Z,z){let J={section:HZ,type:HZ,description:Z,task:Z,classes:[]},Q=PQ(cZ,z);J.startTime=Q.startTime,J.endTime=Q.endTime,J.id=Q.id,J.active=Q.active,J.done=Q.done,J.crit=Q.crit,J.milestone=Q.milestone,J.vert=Q.vert,cZ=J,wZ.push(J)},"addTaskOrg"),z0=Y(function(){let Z=Y(function(J){let Q=d[J],U="";switch(d[J].raw.startTime.type){case"prevTaskEnd":{let O=NZ(Q.prevTaskId);Q.startTime=O.endTime;break}case"getStartDate":if(U=$Z(void 0,ZZ,d[J].raw.startTime.startData),U)d[J].startTime=U;break}if(d[J].startTime){if(d[J].endTime=g0(d[J].startTime,ZZ,d[J].raw.endTime.data,jZ),d[J].endTime)d[J].processed=!0,d[J].manualEndTime=(0,a.default)(d[J].raw.endTime.data,"YYYY-MM-DD",!0).isValid(),x0(d[J],ZZ,LZ,XZ)}return d[J].processed},"compileTask"),z=!0;for(let[J,Q]of d.entries())Z(J),z=z&&Q.processed;return z},"compileTasks"),VQ=Y(function(Z,z){let J=z;if(RZ().securityLevel!=="loose")J=(0,m0.sanitizeUrl)(z);Z.split(",").forEach(function(Q){if(NZ(Q)!==void 0)p0(Q,()=>{window.open(J,"_self")}),dZ.set(Q,J)}),_0(Z,"clickable")},"setLink"),_0=Y(function(Z,z){Z.split(",").forEach(function(J){let Q=NZ(J);if(Q!==void 0)Q.classes.push(z)})},"setClass"),bQ=Y(function(Z,z,J){if(RZ().securityLevel!=="loose")return;if(z===void 0)return;let Q=[];if(typeof J==="string"){Q=J.split(/,(?=(?:(?:[^"]*"){2})*[^"]*$)/);for(let O=0;O<Q.length;O++){let M=Q[O].trim();if(M.startsWith('"')&&M.endsWith('"'))M=M.substr(1,M.length-2);Q[O]=M}}if(Q.length===0)Q.push(Z);if(NZ(Z)!==void 0)p0(Z,()=>{w0.runFunc(z,...Q)})},"setClickFun"),p0=Y(function(Z,z){sZ.push(function(){let J=BZ?`${BZ}-${Z}`:Z,Q=document.querySelector(`[id="${J}"]`);if(Q!==null)Q.addEventListener("click",function(){z()})},function(){let J=BZ?`${BZ}-${Z}`:Z,Q=document.querySelector(`[id="${J}-text"]`);if(Q!==null)Q.addEventListener("click",function(){z()})})},"pushFun"),wQ=Y(function(Z,z,J){Z.split(",").forEach(function(Q){bQ(Q,z,J)}),_0(Z,"clickable")},"setClickEvent"),vQ=Y(function(Z){sZ.forEach(function(z){z(Z)})},"bindFunctions"),SQ={getConfig:Y(()=>RZ().gantt,"getConfig"),clear:n0,setDateFormat:zQ,getDateFormat:NQ,enableInclusiveEndDates:JQ,endDatesAreInclusive:KQ,enableTopAxis:qQ,topAxisEnabled:UQ,setAxisFormat:s0,getAxisFormat:a0,setTickInterval:e0,getTickInterval:t0,setTodayMarker:ZQ,getTodayMarker:QQ,setAccTitle:j0,getAccTitle:P0,setDiagramTitle:I0,getDiagramTitle:V0,setDiagramId:i0,setDisplayMode:YQ,getDisplayMode:RQ,setAccDescription:F0,getAccDescription:D0,addSection:HQ,getSections:CQ,getTasks:OQ,addTask:DQ,findTaskById:NZ,addTaskOrg:IQ,setIncludes:GQ,getIncludes:BQ,setExcludes:WQ,getExcludes:XQ,setClickEvent:wQ,setLink:VQ,getLinks:LQ,bindFunctions:vQ,parseDuration:u0,isInvalidDate:f0,setWeekday:MQ,getWeekday:EQ,setWeekend:AQ};function tZ(Z,z,J){let Q=!0;while(Q)Q=!1,J.forEach(function(U){let O="^\\s*"+U+"\\s*$",M=new RegExp(O);if(Z[0].match(M))z[U]=!0,Z.shift(1),Q=!0})}Y(tZ,"getTaskTags");var EZ=qZ(lZ(),1),fQ=qZ(c0(),1);EZ.default.extend(fQ.default);var xQ=Y(function(){t.debug("Something is calling, setConf, remove the call")},"setConf"),J0={monday:B0,tuesday:W0,wednesday:X0,thursday:L0,friday:H0,saturday:C0,sunday:G0},TQ=Y((Z,z)=>{let J=[...Z].map(()=>-1/0),Q=[...Z].sort((O,M)=>O.startTime-M.startTime||O.order-M.order),U=0;for(let O of Q)for(let M=0;M<J.length;M++)if(O.startTime>=J[M]){if(J[M]=O.endTime,O.order=M+z,M>U)U=M;break}return U},"getMaxIntersections"),JZ,fZ=1e4,uQ=Y(function(Z,z,J,Q){let U=RZ().gantt;Q.db.setDiagramId(z);let O=RZ().securityLevel,M;if(O==="sandbox")M=MZ("#i"+z);let P=O==="sandbox"?MZ(M.nodes()[0].contentDocument.body):MZ("body"),x=O==="sandbox"?M.nodes()[0].contentDocument:document,g=x.getElementById(z);if(JZ=g.parentElement.offsetWidth,JZ===void 0)JZ=1200;if(U.useWidth!==void 0)JZ=U.useWidth;let F=Q.db.getTasks(),h=F.filter((L)=>!L.vert),f=[];for(let L of h)f.push(L.type);f=v(f);let l={},c=2*U.topPadding;if(Q.db.getDisplayMode()==="compact"||U.displayMode==="compact"){let L={};for(let E of h)if(L[E.section]===void 0)L[E.section]=[E];else L[E.section].push(E);let A=0;for(let E of Object.keys(L)){let C=TQ(L[E],A)+1;A+=C,c+=C*(U.barHeight+U.barGap),l[E]=C}}else{c+=h.length*(U.barHeight+U.barGap);for(let L of f)l[L]=h.filter((A)=>A.type===L).length}g.setAttribute("viewBox","0 0 "+JZ+" "+c);let k=P.select(`[id="${z}"]`),H=O0().domain([q0(F,function(L){return L.startTime}),K0(F,function(L){return L.endTime})]).rangeRound([0,JZ-U.leftPadding-U.rightPadding]);function b(L,A){let E=L.startTime,C=A.startTime,q=0;if(E>C)q=1;else if(E<C)q=-1;return q}Y(b,"taskCompare"),F.sort(b),p(F,JZ,c),E0(k,c,JZ,U.useMaxWidth),k.append("text").text(Q.db.getDiagramTitle()).attr("x",JZ/2).attr("y",U.titleTopMargin).attr("class","titleText");function p(L,A,E){let C=U.barHeight,q=C+U.barGap,B=U.topPadding,W=U.leftPadding,G=N0().domain([0,f.length]).range(["#00B9FA","#F95002"]).interpolate(R0);n(q,B,W,A,E,L,Q.db.getExcludes(),Q.db.getIncludes()),S(W,B,A,E),T(L,q,B,W,C,G,A,E),j(q,B,W,C,G),X(W,B,A,E)}Y(p,"makeGantt");function T(L,A,E,C,q,B,W){L.sort((N,V)=>N.vert===V.vert?0:N.vert?1:-1);let G=L.filter((N)=>!N.vert),K=[...new Set(G.map((N)=>N.order))].map((N)=>G.find((V)=>V.order===N));k.append("g").selectAll("rect").data(K).enter().append("rect").attr("x",0).attr("y",function(N,V){return V=N.order,V*A+E-2}).attr("width",function(){return W-U.rightPadding/2}).attr("height",A).attr("class",function(N){for(let[V,w]of f.entries())if(N.type===w)return"section section"+V%U.numberSectionStyles;return"section section0"}).enter();let I=k.append("g").selectAll("rect").data(L).enter(),R=Q.db.getLinks();if(I.append("rect").attr("id",function(N){return z+"-"+N.id}).attr("rx",3).attr("ry",3).attr("x",function(N){if(N.milestone)return H(N.startTime)+C+0.5*(H(N.endTime)-H(N.startTime))-0.5*q;return H(N.startTime)+C}).attr("y",function(N,V){if(V=N.order,N.vert)return U.gridLineStartPadding;return V*A+E}).attr("width",function(N){if(N.milestone)return q;if(N.vert)return 0.08*q;return H(N.renderEndTime||N.endTime)-H(N.startTime)}).attr("height",function(N){if(N.vert)return G.length*(U.barHeight+U.barGap)+U.barHeight*2;return q}).attr("transform-origin",function(N,V){return V=N.order,(H(N.startTime)+C+0.5*(H(N.endTime)-H(N.startTime))).toString()+"px "+(V*A+E+0.5*q).toString()+"px"}).attr("class",function(N){let w="";if(N.classes.length>0)w=N.classes.join(" ");let y=0;for(let[u,_]of f.entries())if(N.type===_)y=u%U.numberSectionStyles;let $="";if(N.active)if(N.crit)$+=" activeCrit";else $=" active";else if(N.done)if(N.crit)$=" doneCrit";else $=" done";else if(N.crit)$+=" crit";if($.length===0)$=" task";if(N.milestone)$=" milestone "+$;if(N.vert)$=" vert "+$;return $+=y,$+=" "+w,"task"+$}),I.append("text").attr("id",function(N){return z+"-"+N.id+"-text"}).text(function(N){return N.task}).attr("font-size",U.fontSize).attr("x",function(N){let V=H(N.startTime),w=H(N.renderEndTime||N.endTime);if(N.milestone)V+=0.5*(H(N.endTime)-H(N.startTime))-0.5*q,w=V+q;if(N.vert)return H(N.startTime)+C;let y=this.getBBox().width;if(y>w-V)if(w+y+1.5*U.leftPadding>W)return V+C-5;else return w+C+5;else return(w-V)/2+V+C}).attr("y",function(N,V){if(N.vert)return U.gridLineStartPadding+G.length*(U.barHeight+U.barGap)+60;return V=N.order,V*A+U.barHeight/2+(U.fontSize/2-2)+E}).attr("text-height",q).attr("class",function(N){let V=H(N.startTime),w=H(N.endTime);if(N.milestone)w=V+q;let y=this.getBBox().width,$="";if(N.classes.length>0)$=N.classes.join(" ");let u=0;for(let[KZ,QZ]of f.entries())if(N.type===QZ)u=KZ%U.numberSectionStyles;let _="";if(N.active)if(N.crit)_="activeCritText"+u;else _="activeText"+u;if(N.done)if(N.crit)_=_+" doneCritText"+u;else _=_+" doneText"+u;else if(N.crit)_=_+" critText"+u;if(N.milestone)_+=" milestoneText";if(N.vert)_+=" vertText";if(y>w-V)if(w+y+1.5*U.leftPadding>W)return $+" taskTextOutsideLeft taskTextOutside"+u+" "+_;else return $+" taskTextOutsideRight taskTextOutside"+u+" "+_+" width-"+y;else return $+" taskText taskText"+u+" "+_+" width-"+y}),RZ().securityLevel==="sandbox"){let N;N=MZ("#i"+z);let V=N.nodes()[0].contentDocument;I.filter(function(w){return R.has(w.id)}).each(function(w){var y=V.querySelector("#"+CSS.escape(z+"-"+w.id)),$=V.querySelector("#"+CSS.escape(z+"-"+w.id+"-text"));let u=y.parentNode;var _=V.createElement("a");_.setAttribute("xlink:href",R.get(w.id)),_.setAttribute("target","_top"),u.appendChild(_),_.appendChild(y),_.appendChild($)})}}Y(T,"drawRects");function n(L,A,E,C,q,B,W,G){if(W.length===0&&G.length===0)return;let D,K;for(let{startTime:w,endTime:y}of B){if(D===void 0||w<D)D=w;if(K===void 0||y>K)K=y}if(!D||!K)return;if((0,EZ.default)(K).diff((0,EZ.default)(D),"year")>5){t.warn("The difference between the min and max time is more than 5 years. This will cause performance issues. Skipping drawing exclude days.");return}let I=Q.db.getDateFormat(),R=[],m=null,N=(0,EZ.default)(D);while(N.valueOf()<=K){if(Q.db.isInvalidDate(N,I,W,G))if(!m)m={start:N,end:N};else m.end=N;else if(m)R.push(m),m=null;N=N.add(1,"d")}k.append("g").selectAll("rect").data(R).enter().append("rect").attr("id",(w)=>z+"-exclude-"+w.start.format("YYYY-MM-DD")).attr("x",(w)=>H(w.start.startOf("day"))+E).attr("y",U.gridLineStartPadding).attr("width",(w)=>H(w.end.endOf("day"))-H(w.start.startOf("day"))).attr("height",q-A-U.gridLineStartPadding).attr("transform-origin",function(w,y){return(H(w.start)+E+0.5*(H(w.end)-H(w.start))).toString()+"px "+(y*L+0.5*q).toString()+"px"}).attr("class","exclude-range")}Y(n,"drawExcludeDays");function o(L,A,E,C){if(E<=0||L>A)return 1/0;let q=A-L,B=EZ.default.duration({[C??"day"]:E}).asMilliseconds();if(B<=0)return 1/0;return Math.ceil(q/B)}Y(o,"getEstimatedTickCount");function S(L,A,E,C){let q=Q.db.getDateFormat(),B=Q.db.getAxisFormat(),W;if(B)W=B;else if(q==="D")W="%d";else W=U.axisFormat??"%Y-%m-%d";let G=Y0(H).tickSize(-C+A+U.gridLineStartPadding).tickFormat(pZ(W)),K=/^([1-9]\d*)(millisecond|second|minute|hour|day|week|month)$/.exec(Q.db.getTickInterval()||U.tickInterval);if(K!==null){let I=parseInt(K[1],10);if(isNaN(I)||I<=0)t.warn(`Invalid tick interval value: "${K[1]}". Skipping custom tick interval.`);else{let R=K[2],m=Q.db.getWeekday()||U.weekday,N=H.domain(),V=N[0],w=N[1],y=o(V,w,I,R);if(y>fZ)t.warn(`The tick interval "${I}${R}" would generate ${y} ticks, which exceeds the maximum allowed (${fZ}). This may indicate an invalid date or time range. Skipping custom tick interval.`);else switch(R){case"millisecond":G.ticks(xZ.every(I));break;case"second":G.ticks(TZ.every(I));break;case"minute":G.ticks(uZ.every(I));break;case"hour":G.ticks(gZ.every(I));break;case"day":G.ticks(hZ.every(I));break;case"week":G.ticks(J0[m].every(I));break;case"month":G.ticks(_Z.every(I));break}}}if(k.append("g").attr("class","grid").attr("transform","translate("+L+", "+(C-50)+")").call(G).selectAll("text").style("text-anchor","middle").attr("fill","#000").attr("stroke","none").attr("font-size",10).attr("dy","1em"),Q.db.topAxisEnabled()||U.topAxis){let I=U0(H).tickSize(-C+A+U.gridLineStartPadding).tickFormat(pZ(W));if(K!==null){let R=parseInt(K[1],10);if(isNaN(R)||R<=0)t.warn(`Invalid tick interval value: "${K[1]}". Skipping custom tick interval.`);else{let m=K[2],N=Q.db.getWeekday()||U.weekday,V=H.domain(),w=V[0],y=V[1];if(o(w,y,R,m)<=fZ)switch(m){case"millisecond":I.ticks(xZ.every(R));break;case"second":I.ticks(TZ.every(R));break;case"minute":I.ticks(uZ.every(R));break;case"hour":I.ticks(gZ.every(R));break;case"day":I.ticks(hZ.every(R));break;case"week":I.ticks(J0[N].every(R));break;case"month":I.ticks(_Z.every(R));break}}}k.append("g").attr("class","grid").attr("transform","translate("+L+", "+A+")").call(I).selectAll("text").style("text-anchor","middle").attr("fill","#000").attr("stroke","none").attr("font-size",10)}}Y(S,"makeGrid");function j(L,A){let E=0,C=Object.keys(l).map((q)=>[q,l[q]]);k.append("g").selectAll("text").data(C).enter().append(function(q){let B=q[0].split(M0.lineBreakRegex),W=-(B.length-1)/2,G=x.createElementNS("http://www.w3.org/2000/svg","text");G.setAttribute("dy",W+"em");for(let[D,K]of B.entries()){let I=x.createElementNS("http://www.w3.org/2000/svg","tspan");if(I.setAttribute("alignment-baseline","central"),I.setAttribute("x","10"),D>0)I.setAttribute("dy","1em");I.textContent=K,G.appendChild(I)}return G}).attr("x",10).attr("y",function(q,B){if(B>0)for(let W=0;W<B;W++)return E+=C[B-1][1],q[1]*L/2+E*L+A;else return q[1]*L/2+A}).attr("font-size",U.sectionFontSize).attr("class",function(q){for(let[B,W]of f.entries())if(q[0]===W)return"sectionTitle sectionTitle"+B%U.numberSectionStyles;return"sectionTitle"})}Y(j,"vertLabels");function X(L,A,E,C){let q=Q.db.getTodayMarker();if(q==="off")return;let B=k.append("g").attr("class","today"),W=new Date,G=B.append("line");if(G.attr("x1",H(W)+L).attr("x2",H(W)+L).attr("y1",U.titleTopMargin).attr("y2",C-U.titleTopMargin).attr("class","today"),q!=="")G.attr("style",q.replace(/,/g,";"))}Y(X,"drawToday");function v(L){let A={},E=[];for(let C=0,q=L.length;C<q;++C)if(!Object.prototype.hasOwnProperty.call(A,L[C]))A[L[C]]=!0,E.push(L[C]);return E}Y(v,"checkUnique")},"draw"),gQ={setConf:xQ,draw:uQ},hQ=Y((Z)=>`
  .mermaid-main-font {
        font-family: ${Z.fontFamily};
  }

  .exclude-range {
    fill: ${Z.excludeBkgColor};
  }

  .section {
    stroke: none;
    opacity: 0.2;
  }

  .section0 {
    fill: ${Z.sectionBkgColor};
  }

  .section2 {
    fill: ${Z.sectionBkgColor2};
  }

  .section1,
  .section3 {
    fill: ${Z.altSectionBkgColor};
    opacity: 0.2;
  }

  .sectionTitle0 {
    fill: ${Z.titleColor};
  }

  .sectionTitle1 {
    fill: ${Z.titleColor};
  }

  .sectionTitle2 {
    fill: ${Z.titleColor};
  }

  .sectionTitle3 {
    fill: ${Z.titleColor};
  }

  .sectionTitle {
    text-anchor: start;
    font-family: ${Z.fontFamily};
  }


  /* Grid and axis */

  .grid .tick {
    stroke: ${Z.gridColor};
    opacity: 0.8;
    shape-rendering: crispEdges;
  }

  .grid .tick text {
    font-family: ${Z.fontFamily};
    fill: ${Z.textColor};
  }

  .grid path {
    stroke-width: 0;
  }


  /* Today line */

  .today {
    fill: none;
    stroke: ${Z.todayLineColor};
    stroke-width: 2px;
  }


  /* Task styling */

  /* Default task */

  .task {
    stroke-width: 2;
  }

  .taskText {
    text-anchor: middle;
    font-family: ${Z.fontFamily};
  }

  .taskTextOutsideRight {
    fill: ${Z.taskTextDarkColor};
    text-anchor: start;
    font-family: ${Z.fontFamily};
  }

  .taskTextOutsideLeft {
    fill: ${Z.taskTextDarkColor};
    text-anchor: end;
  }


  /* Special case clickable */

  .task.clickable {
    cursor: pointer;
  }

  .taskText.clickable {
    cursor: pointer;
    fill: ${Z.taskTextClickableColor} !important;
    font-weight: bold;
  }

  .taskTextOutsideLeft.clickable {
    cursor: pointer;
    fill: ${Z.taskTextClickableColor} !important;
    font-weight: bold;
  }

  .taskTextOutsideRight.clickable {
    cursor: pointer;
    fill: ${Z.taskTextClickableColor} !important;
    font-weight: bold;
  }


  /* Specific task settings for the sections*/

  .taskText0,
  .taskText1,
  .taskText2,
  .taskText3 {
    fill: ${Z.taskTextColor};
  }

  .task0,
  .task1,
  .task2,
  .task3 {
    fill: ${Z.taskBkgColor};
    stroke: ${Z.taskBorderColor};
  }

  .taskTextOutside0,
  .taskTextOutside2
  {
    fill: ${Z.taskTextOutsideColor};
  }

  .taskTextOutside1,
  .taskTextOutside3 {
    fill: ${Z.taskTextOutsideColor};
  }


  /* Active task */

  .active0,
  .active1,
  .active2,
  .active3 {
    fill: ${Z.activeTaskBkgColor};
    stroke: ${Z.activeTaskBorderColor};
  }

  .activeText0,
  .activeText1,
  .activeText2,
  .activeText3 {
    fill: ${Z.taskTextDarkColor} !important;
  }


  /* Completed task */

  .done0,
  .done1,
  .done2,
  .done3 {
    stroke: ${Z.doneTaskBorderColor};
    fill: ${Z.doneTaskBkgColor};
    stroke-width: 2;
  }

  .doneText0,
  .doneText1,
  .doneText2,
  .doneText3 {
    fill: ${Z.taskTextDarkColor} !important;
  }

  /* Done task text displayed outside the bar sits against the diagram background,
     not against the done-task bar, so it must use the outside/contrast color. */
  .doneText0.taskTextOutsideLeft,
  .doneText0.taskTextOutsideRight,
  .doneText1.taskTextOutsideLeft,
  .doneText1.taskTextOutsideRight,
  .doneText2.taskTextOutsideLeft,
  .doneText2.taskTextOutsideRight,
  .doneText3.taskTextOutsideLeft,
  .doneText3.taskTextOutsideRight {
    fill: ${Z.taskTextOutsideColor} !important;
  }


  /* Tasks on the critical line */

  .crit0,
  .crit1,
  .crit2,
  .crit3 {
    stroke: ${Z.critBorderColor};
    fill: ${Z.critBkgColor};
    stroke-width: 2;
  }

  .activeCrit0,
  .activeCrit1,
  .activeCrit2,
  .activeCrit3 {
    stroke: ${Z.critBorderColor};
    fill: ${Z.activeTaskBkgColor};
    stroke-width: 2;
  }

  .doneCrit0,
  .doneCrit1,
  .doneCrit2,
  .doneCrit3 {
    stroke: ${Z.critBorderColor};
    fill: ${Z.doneTaskBkgColor};
    stroke-width: 2;
    cursor: pointer;
    shape-rendering: crispEdges;
  }

  .milestone {
    transform: rotate(45deg) scale(0.8,0.8);
  }

  .milestoneText {
    font-style: italic;
  }
  .doneCritText0,
  .doneCritText1,
  .doneCritText2,
  .doneCritText3 {
    fill: ${Z.taskTextDarkColor} !important;
  }

  /* Done-crit task text outside the bar — same reasoning as doneText above. */
  .doneCritText0.taskTextOutsideLeft,
  .doneCritText0.taskTextOutsideRight,
  .doneCritText1.taskTextOutsideLeft,
  .doneCritText1.taskTextOutsideRight,
  .doneCritText2.taskTextOutsideLeft,
  .doneCritText2.taskTextOutsideRight,
  .doneCritText3.taskTextOutsideLeft,
  .doneCritText3.taskTextOutsideRight {
    fill: ${Z.taskTextOutsideColor} !important;
  }

  .vert {
    stroke: ${Z.vertLineColor};
  }

  .vertText {
    font-size: 15px;
    text-anchor: middle;
    fill: ${Z.vertLineColor} !important;
  }

  .activeCritText0,
  .activeCritText1,
  .activeCritText2,
  .activeCritText3 {
    fill: ${Z.taskTextDarkColor} !important;
  }

  .titleText {
    text-anchor: middle;
    font-size: 18px;
    fill: ${Z.titleColor||Z.textColor};
    font-family: ${Z.fontFamily};
  }
`,"getStyles"),_Q=hQ,lQ={parser:l0,db:SQ,renderer:gQ,styles:_Q};export{lQ as diagram};
