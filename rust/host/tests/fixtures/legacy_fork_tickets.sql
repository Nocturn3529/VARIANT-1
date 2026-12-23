BEGIN;
PRAGMA defer_foreign_keys = ON;
INSERT INTO "astb_chat_runtime" VALUES('chat:branch_5dc7baadf669487b92075edbb0845125','active','trusted-local.v1','ipython.portable.v6','chat.ipython.v2','previous','locked','trusted-local.v1',15,'disclosure.topk.v1','1','',42,'',0,'ready',0,0,0.0,'','{}','{}','complete','',2,1798004849.2076311,1798004849.208349,NULL);
INSERT INTO "astb_input_ticket" VALUES('legacy','','','chat:branch_5dc7baadf669487b92075edbb0845125','follow_up','queued by Python','parked','','','','',1798004849.2089229,1798004849.2099829,NULL,NULL,NULL,'{}','interruption');
INSERT OR REPLACE INTO "astb_input_queue_revision" VALUES('chat:branch_5dc7baadf669487b92075edbb0845125',2);
COMMIT;
