#include <stdint.h>
#include <windows.h>
#include <stdio.h>
#include <share.h>
#include <stdlib.h>
#include <string.h>
typedef void (__cdecl *callback_t)(int32_t,const char*,void*);
static callback_t cb;
static void* ctx;
static int running;
static int task_id;
static int battles;
static int processing_qty;
static int processing_starts;
static HANDLE message_thread;
static volatile LONG pending_terminal;
static char scenario[128];
static char task[128];
static char params[65536];
static char directory[2048];
#define API __declspec(dllexport)
// The cancellation watcher reads this file concurrently; fopen_s uses exclusive write sharing.
static void trace(const char* tag,const char* value){char path[4096];snprintf(path,sizeof(path),"%s/core-fixture-trace.txt",directory);FILE* f=_fsopen(path,"ab",_SH_DENYNO);if(f){fprintf(f,"%s:%s\n",tag,value);fclose(f);}}
static void emit(int message,const char* fields){char payload[65536];snprintf(payload,sizeof(payload),"{\"taskid\":%d,\"taskchain\":\"%s\"%s}",task_id,task,fields);cb(message,payload,ctx);}
API const char* AsstGetVersion(void){
#ifdef STOCK_CORE
    return "6.23.3";
#else
    return "v6.23.3+patches.8";
#endif
}
API uint8_t AsstSetUserDir(const char* path){strncpy_s(directory,sizeof(directory),path,_TRUNCATE);trace("user",path);return 1;}
API uint8_t AsstLoadResource(const char* path){trace("resource",path);return 1;}
API uint8_t AsstSetStaticOption(int32_t id,const char* value){char line[256];snprintf(line,sizeof(line),"%d=%s",id,value);trace("static",line);return 1;}
API void* AsstCreateEx(callback_t callback,void* context){cb=callback;ctx=context;running=0;task_id=0;battles=0;processing_qty=0;processing_starts=0;trace("create","once");return (void*)1;}
API void* AsstCreate(void){return (void*)2;}
API void AsstDestroy(void* h){if(h==(void*)2)return;if(message_thread){WaitForSingleObject(message_thread,INFINITE);CloseHandle(message_thread);message_thread=NULL;}trace("destroy","once");cb=NULL;ctx=NULL;running=0;}
API void AsstSetConnectionExtras(const char* name,const char* value){trace("extras",value);}
API uint8_t AsstSetInstanceOption(void* h,int32_t id,const char* value){char line[256];snprintf(line,sizeof(line),"%d=%s",id,value);trace("instance",line);return id!=5||strcmp(value,"0")==0;}
API uint8_t AsstConnect(void* h,const char* adb,const char* address,const char* preset){trace("connect",preset);strncpy_s(scenario,sizeof(scenario),address,_TRUNCATE);cb(2,strcmp(address,"ordinary")==0?"{\"what\":\"FastestWayToScreencap\",\"details\":{\"method\":\"Adb\"}}":"{\"what\":\"FastestWayToScreencap\",\"details\":{\"method\":\"MumuExtras\"}}",ctx);return 1;}
API int32_t AsstAppendTask(void* h,const char* name,const char* body){if(h==(void*)2){trace("validate",name);return strstr(body,"rejected.json")?0:1;}if(InterlockedCompareExchange(&pending_terminal,0,0)){trace("append_before_terminal","bad");return 0;}strncpy_s(task,sizeof(task),name,_TRUNCATE);strncpy_s(params,sizeof(params),body,_TRUNCATE);trace("task",name);trace("append",params);return ++task_id;}
static void process_node(const char* name,const char* result){char fields[2048];snprintf(fields,sizeof(fields),",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"%s\"%s}",name,result);emit(20002,fields);}
static void fight_drops(void){
    emit(20003,",\"subtask\":\"StageDropsTask\",\"what\":\"StageDrops\",\"details\":{\"stars\":3,\"stage\":{\"stageCode\":\"1-7\",\"stageId\":\"main_01-07\"},\"drops\":[]}");
}
static void fight_stop(const char* reason){
    char fields[512];
    snprintf(fields,sizeof(fields),",\"subtask\":\"FightTimesTask\",\"what\":\"FightStopped\",\"details\":{\"reason\":\"%s\",\"times_finished\":0}",reason);
    emit(20003,fields);
}
static void shop_result(const char* reason){
    char fields[512];
    emit(20001,",\"subtask\":\"EventShopTask\",\"details\":{}");
    snprintf(fields,sizeof(fields),",\"subtask\":\"EventShopTask\",\"what\":\"EventShopResult\",\"details\":{\"reason\":\"%s\",\"purchased_count\":0}",reason);
    emit(20003,fields);
    emit(strcmp(reason,"failed")==0?20000:20002,fields);
}
static void copilot_result(const char* stage, const char* outcome, int stars, int adverse, int attempt, int restart){
    char fields[1024];
    snprintf(fields,sizeof(fields),",\"what\":\"CopilotBattleResult\",\"details\":{\"stage_name\":\"%s\",\"outcome\":\"%s\",\"stars\":%d,\"is_adverse\":%s,\"leaked\":false,\"attempt\":%d,\"will_restart\":%s}",stage,outcome,stars,adverse?"true":"false",attempt,restart?"true":"false");
    emit(20003,fields);
}
static void processing_stage(void){
if(strcmp(task,"Infrast")==0){emit(20003,",\"what\":\"InfrastConfirmButton\",\"details\":{}");return;}
const char* first=strstr(params,"Planner@Processing0@");if(!first)return;
char name[256];int length=0;while(first[length]&&first[length]!='"'&&length<255){name[length]=first[length];length++;}name[length]=0;
if(strstr(name,"@FindRecipe")){processing_qty=strstr(scenario,"processing_zero")?0:1;process_node(name,"");process_node("Recipe0","");return;}
if(strstr(name,"@Increase")){processing_qty++;process_node(name,"");return;}
if(strstr(name,"@Decrease")){if(processing_qty>0)processing_qty--;process_node(name,"");return;}
if(strstr(name,"@Quantity")){
    char quantity[64];
    snprintf(quantity,sizeof(quantity),",\"result\":{\"text\":\"%d\"}",processing_qty);
    process_node("Quantity",quantity);
    return;
}
if(strstr(name,"@Probe")){
    if(!strstr(scenario,"empty_probe")){
        int low = strstr(scenario,"low_mood") != NULL
            || (strstr(scenario,"batch_backoff") != NULL && (processing_qty >= 2 || processing_starts >= 1));
        process_node(low?"Planner@Processing0@LowMood":"Planner@Processing0@Workshop","");
    }
    return;
}
if(strstr(name,"@Start")){
    processing_starts++;
    processing_qty=strstr(scenario,"processing_zero")?0:1;
    if(strstr(scenario,"out_of_order")){
        process_node("Planner@Processing0@Workshop","");process_node("Planner@Processing0@Obtain","");process_node(name,"");
    }else{
        process_node(name,"");process_node("Planner@Processing0@Obtain","");process_node("Planner@Processing0@Workshop","");
    }
    return;
}
process_node(name,"");
}
static void clearance_stage(void){
const char* badge=strstr(params,"Planner@Raid");
if(badge && strstr(badge,"@Begin")){
    const char* end=strstr(badge,"@Begin"); char name[256];
    snprintf(name,sizeof(name),"%.*s@ClickedCorrectStage",(int)(end-badge),badge);
    if(strstr(scenario,"leaf"))strcpy_s(name,sizeof(name),"ClickedCorrectStage");
    process_node(name,strstr(scenario,"bad_header")?",\"result\":{\"text\":\"WRONG\"}":strstr(scenario,"reopen")?",\"result\":{\"text\":\"EV-EX-8\"}":",\"result\":{\"text\":\"EX-1\"}");
    const char* outcome = strstr(scenario,"white") || strstr(scenario,"bad_header") ? "Completed" : strstr(scenario,"unknown") ? "Unknown" : "Incomplete";
    snprintf(name,sizeof(name),"%.*s@%s",(int)(end-badge),badge,outcome);
    if(strstr(scenario,"leaf"))strcpy_s(name,sizeof(name),outcome);
    process_node(name,"");
    if(strstr(scenario,"ambiguous")){
        snprintf(name,sizeof(name),"%.*s@Completed",(int)(end-badge),badge);
        process_node(name,"");
    }
    return;
}

if(strstr(scenario,"reopen")){
    if(strcmp(task,"Fight")==0){
        if(strstr(scenario,"no_sanity")){fight_stop("insufficient_sanity");return;}
        emit(20003,strstr(scenario,"wrong_stage")
            ?",\"subtask\":\"StageDropsTask\",\"what\":\"StageDrops\",\"details\":{\"stars\":3,\"stage\":{\"stageCode\":\"EV-9\",\"stageId\":\"main_09_rep\"},\"drops\":[]}"
            :",\"subtask\":\"StageDropsTask\",\"what\":\"StageDrops\",\"details\":{\"stars\":3,\"stage\":{\"stageCode\":\"EV-1\",\"stageId\":\"main_01_rep\"},\"drops\":[]}");
        return;
    }
    if(strstr(params,"Planner@Reopen0@StageNavigationBegin")){
        process_node("ClickedCorrectStage",",\"result\":{\"text\":\"EV-1\"}");
        process_node("UsePrtsSuccessCheck","");
        return;
    }
    if(strstr(params,"Planner@Reopen1@StageNavigationBegin")){
        process_node("ClickedCorrectStage",",\"result\":{\"text\":\"EV-2\"}");
        process_node("Planner@Reopen1@NoProxy","");
        return;
    }
}
if(strcmp(task,"Copilot")==0){
const char* first=strstr(params,"\"filename\":");char filename[2048];if(!first)return;first=strchr(first,':')+1;while(*first==' ')first++;int length=1;while(first[length]&&!(first[length]=='"'&&first[length-1]!='\\')&&length<2046)length++;length++;memcpy(filename,first,length);filename[length]=0;
const char* script_stage=strstr(params,"\"EV-EX-8\"")?"act_02":strstr(params,"\"EV-2\"")?"main_02":"stage_x";
char fields[4096];snprintf(fields,sizeof(fields),",\"what\":\"CopilotListLoadTaskFileSuccess\",\"details\":{\"id\":0,\"file_name\":%s,\"stage_name\":\"%s\"}",filename,script_stage);emit(20003,fields);
battles++;
int adverse=strstr(params,"\"is_raid\":true")!=NULL;
#ifdef STOCK_CORE
int defeat=strstr(scenario,"defeat")&&(strstr(scenario,"always")||battles<3);
emit(20002,defeat?",\"subtask\":\"ProcessTask\",\"first\":[\"Copilot@WaitUntilEndOfAction\"],\"details\":{\"task\":\"FightMissionFailed\"}":adverse?",\"subtask\":\"ProcessTask\",\"first\":[\"Copilot@WaitUntilEndOfAction\"],\"details\":{\"task\":\"StageDrops-Stars-Adverse\"}":",\"subtask\":\"ProcessTask\",\"first\":[\"Copilot@WaitUntilEndOfAction\"],\"details\":{\"task\":\"StageDrops-Stars-3\"}");
#else
int attempt=1;
if(strstr(scenario,"defeat") && (strstr(scenario,"always") || battles==1)){
    for(;attempt<=3;attempt++)copilot_result(script_stage,"defeat",0,0,attempt,1);
}
if(strstr(scenario,"always_defeat"))copilot_result(script_stage,"defeat",0,0,attempt,0);
else copilot_result(script_stage,"victory",strstr(scenario,"nonperfect")?2:3,adverse,attempt,0);
#endif
return;}

if(strstr(params,"ClickCornerUntilStartButton")){process_node("BattleStartPreFlag","");return;}
if(strstr(params,"@PlotBegin")){process_node("PlotPanel","");process_node("BattleStartPlot","");process_node("SkipBattlePlotConfirm","");process_node("EndOfPlot","");process_node("PlotReturned","");return;}
if(strstr(params,"@Area")||strstr(params,"@SwitchArea")){process_node("Map","");return;}
if(strstr(params,"@Terminal")){process_node("Terminal","");return;}
process_node("Navigation","");
}
static void commerce_stage(void){
if(strstr(scenario,"commerce_medicine")){
    if(strcmp(task,"Fight")==0){
        if(strstr(params,"\"medicine\":1,"))emit(20003,",\"subtask\":\"MedicineCounterTask\",\"what\":\"UseMedicine\",\"details\":{\"count\":1}");
        emit(20003,strstr(scenario,"wrong_stage")
            ?",\"subtask\":\"StageDropsTask\",\"what\":\"StageDrops\",\"details\":{\"stars\":3,\"stage\":{\"stageCode\":\"2-7\",\"stageId\":\"main_02-07\"},\"drops\":[]}"
            :",\"subtask\":\"StageDropsTask\",\"what\":\"StageDrops\",\"details\":{\"stars\":3,\"stage\":{\"stageCode\":\"1-7\",\"stageId\":\"main_01-07\"},\"drops\":[]}");
        return;
    }
    if(strstr(params,"SS@Store@Begin")){
        shop_result(battles++<2?"underfunded":"unlimited_reached");
        return;
    }
    if(strstr(params,"@FromActivity")){process_node("ShopReady","");return;}
}
if(strcmp(task,"Fight")==0){if(strstr(scenario,"reopen"))fight_drops();return;}
if(strstr(params,"SS@Store@Begin")){
    const char* reason=strstr(scenario,"plugin_failed")?"failed":
        strstr(scenario,"underfunded") || (strstr(scenario,"reopen")&&battles++==0)?"underfunded":"completed";
    shop_result(reason);
    return;
}
if(strstr(params,"Planner@Rewards0@ToHome")){process_node("Planner@Rewards0@MissionReady","");process_node("Planner@Rewards0@MissionControls",",\"result\":{\"text\":\"一键领取\",\"rect\":[100,100,100,30]}");if(!strstr(scenario,"no_receipt")){process_node("Planner@Rewards0@Claim","");process_node("Planner@Rewards0@Received","");}return;}
if(strstr(params,"@Open")){if(!strstr(scenario,"no_shop_ready"))process_node("ShopReady","");return;}
process_node("Navigation","");
}
static void rescue_stage(void){
if(strcmp(task,"Copilot")==0){battles++;return;}
if(strstr(params,"@Stage0")){if(!(battles&&strstr(scenario,"wrong_map")))process_node("Planner@Rescue@Stage0","");return;}
if(strstr(params,"@Wait")){process_node("Planner@Rescue@SettledGeneric","");if(!strstr(scenario,"no_ready"))process_node("Planner@Rescue@Ready","");return;}
process_node("Fight@Annihilation@UnableToAgent2","");
}
static void production_stage(void){
if(strcmp(task,"Infrast")!=0)return;
const char* products[]={"OriginiumShard","PureGold","PureGold","MiddleBattleRecord","Money","SyntheticJade"};
for(int i=0;i<(strstr(scenario,"incomplete")?5:6);i++){char fields[1024];snprintf(fields,sizeof(fields),",\"what\":\"ProductOfFacility\",\"details\":{\"facility\":\"%s\",\"index\":%d,\"product\":\"%s\"}",i<4?"Mfg":"Trade",i<4?i:i-4,products[i]);emit(20003,fields);}
}
typedef struct {int id;char task[128];int missing;callback_t callback;void* context;} delayed_message;
static DWORD WINAPI deliver_delayed(LPVOID argument){
delayed_message* message=(delayed_message*)argument;char payload[1024];Sleep(50);
snprintf(payload,sizeof(payload),"{\"taskid\":%d,\"taskchain\":\"%s\"}",message->id+1,message->task);message->callback(10002,payload,message->context);
snprintf(payload,sizeof(payload),"{\"taskid\":%d,\"taskchain\":\"Foreign\"}",message->id);message->callback(10002,payload,message->context);
Sleep(50);snprintf(payload,sizeof(payload),"{\"taskid\":%d,\"taskchain\":\"%s\",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"LateBusiness\"}}",message->id,message->task);message->callback(20002,payload,message->context);
InterlockedExchange(&pending_terminal,0);
if(!message->missing){snprintf(payload,sizeof(payload),"{\"taskid\":%d,\"taskchain\":\"%s\"}",message->id,message->task);message->callback(10002,payload,message->context);}
free(message);return 0;
}
API uint8_t AsstStart(void* h){emit(10001,"");
    if(strstr(scenario,"native_recipe") && strcmp(task,"Infrast")==0){
        if(strstr(params,"\"originium_shard_recipe\"") && !strstr(scenario,"missing")){
            char fields[512];
            const char* recipe=strstr(scenario,"rock")?"Orirock":"Device";
            snprintf(fields,sizeof(fields),",\"what\":\"OriginiumShardRecipeSelected\",\"details\":{\"facility\":\"Mfg\",\"index\":0,\"recipe\":\"%s\",\"already_max\":true}",recipe);
            emit(20003,fields);
            if(strstr(scenario,"failed"))emit(20003,",\"what\":\"OriginiumShardRecipeFailed\",\"details\":{\"facility\":\"Mfg\",\"index\":1,\"recipe\":\"Device\",\"stage\":\"verify_product_changed\"}");
        }
        emit(10002,"");return 1;
    }
    if(strstr(scenario,"stock_daily")){
        if(strcmp(task,"StartUp")==0)cb(20002,"{\"taskchain\":\"StartUp\",\"taskid\":0,\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"Home\"}}",ctx);
        if(strcmp(task,"Fight")==0){
            if(strstr(params,"Annihilation"))emit(20003,",\"what\":\"StageDrops\",\"details\":{\"annihilation_weekly_process\":[400,1800]}");
            else fight_drops();
        }
        emit(10002,"");return 1;
    }

    if(strstr(scenario,"commerce_blacklist") && strstr(params,"SS@Store@Begin")) {
        if(!strstr(params,"\"params\":{\"event_shop\":{\"blacklist\":") || !strstr(params,"模组增补仪") || !strstr(params,"模组增补条") || !strstr(params,"家具零件")) {
            emit(10000,"");return 1;
        }
    }

    if(strstr(params,"adb_reconnected")||strstr(params,"adb_disconnect")){
        cb(2,"{\"what\":\"Reconnecting\"}",ctx);
        if(strstr(params,"adb_disconnect")){
            cb(2,"{\"what\":\"Disconnect\"}",ctx);
            return 1;
        }
        cb(2,"{\"what\":\"Reconnected\"}",ctx);
        emit(10002,"");
        return 1;
    }
    if(strstr(scenario,"shop_preparation")){if(strcmp(task,"StartUp")==0){emit(20001,",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"GameStart\"}");process_node("Home","");}if(strcmp(task,"Fight")==0){if(strstr(scenario,"disconnect")){emit(20001,",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"OfflineConfirm\"}");return 1;}fight_drops();}emit(10002,"");return 1;}if(strstr(params,"login_receipt")){emit(20001,",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"Private@GameStart\"}");emit(20002,",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"Private@Home\"}");emit(10002,"");return 1;}if(strstr(params,"startup_dialog")){emit(20001,",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"Private@OfflineConfirm\"}");process_node("GameStart","");process_node("Home","");emit(10002,"");return 1;}if(strstr(params,"unrelated_offline_field")){emit(20003,",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"Private@OfflineConfirm\"}");emit(20001,",\"subtask\":\"OtherTask\",\"details\":{\"task\":\"Private@OfflineConfirm\"}");emit(10002,"");return 1;}if(strstr(params,"delayed")){if(message_thread){WaitForSingleObject(message_thread,INFINITE);CloseHandle(message_thread);}delayed_message* message=(delayed_message*)calloc(1,sizeof(delayed_message));message->id=task_id;strcpy_s(message->task,sizeof(message->task),task);message->missing=strstr(params,"missing_terminal")!=NULL;message->callback=cb;message->context=ctx;InterlockedExchange(&pending_terminal,1);message_thread=CreateThread(NULL,0,deliver_delayed,message,0,NULL);return message_thread!=NULL;}if(strstr(scenario,"production")){production_stage();emit(10002,"");return 1;}if(strstr(scenario,"rescue")){rescue_stage();emit(10002,"");return 1;}if(strstr(scenario,"commerce")){commerce_stage();emit(strstr(scenario,"plugin_failed")&&strstr(params,"SS@Store@Begin")?10000:10002,"");return 1;}if(strstr(scenario,"clearance")){clearance_stage();emit(10002,"");return 1;}if(strstr(scenario,"processing")){processing_stage();emit(10002,"");return 1;}if(strstr(params,"start_error")){return 0;}if(strstr(params,"slow")){running=1;return 1;}if(strstr(params,"disconnect")){emit(20001,",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"Private@OfflineConfirm\"}");return 1;}if(strstr(params,"failed")){emit(10000,",\"details\":{\"reason\":\"fixture failure\"}");return 1;}if(strstr(params,"malformed")){cb(20002,"{broken",ctx);return 1;}if(strstr(params,"no_terminal")){return 1;}if(strstr(params,"reward_claim")){const char* names[]={"MissionReady","MissionControls","Claim","Received"};for(int i=0;i<4;i++){char extra[512];snprintf(extra,sizeof(extra),",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"%s\"}",names[i]);emit(20002,extra);}}emit(10002,"");return 1;}
API uint8_t AsstStop(void* h){if(cb&&(strstr(params,"late_offline")||strstr(scenario,"late_offline"))){emit(20001,",\"subtask\":\"ProcessTask\",\"details\":{\"task\":\"Private@OfflineConfirm\"}");}if(cb&&strstr(params,"late_error")){emit(10000,",\"details\":{\"reason\":\"late fixture failure\"}");}if(running&&cb){emit(10004,"");}running=0;trace("stop","yes");return 1;}
API uint8_t AsstRunning(void* h){return (uint8_t)running;}

API uint64_t AsstGetImage(void* h, void* buffer, uint64_t capacity){
char path[4096];snprintf(path,sizeof(path),"%s/raid-image.png",directory);
FILE* file=NULL;fopen_s(&file,path,"rb");
if(file){fseek(file,0,SEEK_END);long size=ftell(file);rewind(file);if(size<0 || (uint64_t)size>capacity){fclose(file);return UINT64_MAX;}size_t read=fread(buffer,1,(size_t)size,file);fclose(file);return read;}

static const unsigned char png[] = {137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82,0,0,0,1,0,0,0,1,8,6,0,0,0,31,21,196,137,0,0,0,11,73,68,65,84,120,156,99,248,15,4,0,9,251,3,253,251,94,107,43,0,0,0,0,73,69,78,68,174,66,96,130};
if(capacity < sizeof(png)) return UINT64_MAX; memcpy(buffer,png,sizeof(png)); return sizeof(png);
}
