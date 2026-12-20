unit BridgeManagerMain;

interface

uses
  Winapi.Windows,
  Winapi.Messages,
  Winapi.CommCtrl,
  Winapi.UxTheme,
  Winapi.ShellAPI,
  System.SysUtils,
  System.Classes,
  System.Generics.Collections,
  System.JSON,
  System.UITypes,
  System.Math,
  System.IOUtils,
  System.Net.URLClient,
  System.Net.HttpClient,
  Vcl.Forms,
  Vcl.Controls,
  Vcl.StdCtrls,
  Vcl.ComCtrls,
  Vcl.ExtCtrls,
  Vcl.Graphics,
  Vcl.Dialogs;

type
  TProfileRow = record
    Model: string;
    RawModel: string;
    BaseUrl: string;
    Proxy: string;
    Route: string;
    Transport: string;
    Effort: string;
    EffortChoices: TArray<string>;
    EffortLocked: Boolean;
    IdentityOverride: Boolean;
    IdentityOverrideDefault: Boolean;
    IdentityOverrideMode: string;
    IdentityOverrideSource: string;
    Protocol: string;
    FileName: string;
    Active: Boolean;
  end;

  TStatusSnapshot = record
    Online: Boolean;
    HasProfile: Boolean;
    Model: string;
    Effort: string;
    FileName: string;
    Stamp: string;
    SettingsDir: string;
    Detail: string;
    ActiveIssueCode: string;
    ActiveIssueRequestedFile: string;
    ActiveIssueMessage: string;
    FailedProfilesSummary: string;
  end;

  TMainForm = class(TForm)
  private
    FBridgeUrl: string;
    FLocalAuthToken: string;
    FRows: TArray<TProfileRow>;
    FEffortBox: TComboBox;
    FEffortLabel: TLabel;
    FIdentityLabel: TLabel;
    FIdentityBox: TComboBox;
    FDeepTestButton: TButton;
    FDiagButton: TButton;
    FActiveFile: string;
    FActiveIssueLogged: string;
    FFailedProfilesLogged: string;
    FBridgeRoot: string;
    FTopPanel: TPanel;
    FAccentPanel: TPanel;
    FStatusPanel: TPanel;
    FStatusDotLabel: TLabel;
    FTitleLabel: TLabel;
    FStatusLabel: TLabel;
    FCurrentModelLabel: TLabel;
    FHintLabel: TLabel;
    FContentPanel: TPanel;
    FListPanel: TPanel;
    FListTitleLabel: TLabel;
    FListHintLabel: TLabel;
    FTestResultLabel: TLabel;
    FProfileList: TListView;
    FLogPanel: TPanel;
    FLogTitleLabel: TLabel;
    FLogMemo: TMemo;
    FLogSplitter: TSplitter;
    FStatusBar: TStatusBar;
    FRefreshButton: TButton;
    FSwitchButton: TButton;
    FTestButton: TButton;
    FStartButton: TButton;
    FStopButton: TButton;
    FPollTimer: TTimer;
    FClosing: Boolean;
    FBusy: Boolean;
    FUpdatingControls: Boolean;
    FTestInFlight: Boolean; // 连通性测试在途：只禁用“测试”按钮，不阻塞窗口
    FDeepTestInFlight: Boolean;
    FDiagInFlight: Boolean;
    FStatusInFlight: Boolean;
    FProfilesBusy: Boolean;
    FProfilesLoaded: Boolean;
    FStatusGen: Int64;
    FProfilesGen: Int64;
    FSettingsStamp: string;
    FWorkerCount: Integer;
    procedure FormShown(Sender: TObject);
    procedure FormResize(Sender: TObject);
    procedure RefreshClick(Sender: TObject);
    procedure SwitchClick(Sender: TObject);
    procedure TestSelectedClick(Sender: TObject);
    procedure DeepTestClick(Sender: TObject);
    procedure DiagClick(Sender: TObject);
    procedure IdentityOverrideSelected(Sender: TObject);
    procedure StartClick(Sender: TObject);
    procedure StopClick(Sender: TObject);
    procedure PollTimer(Sender: TObject);
    procedure ProfileDblClick(Sender: TObject);
    procedure ListSelectItem(Sender: TObject; Item: TListItem;
      Selected: Boolean);
    procedure BuildUi;
    procedure ApplyWindowsAppearance;
    procedure AppendLog(const AText: string);
    procedure QueueToMain(const AProc: TProc);
    procedure SetBusy(const ABusy: Boolean);
    procedure RefreshStatusAsync(const AQuiet: Boolean);
    procedure StartProfilesRefresh(const AQuiet: Boolean);
    procedure UpdateProfileAsync(const AFileName: string; const AEffort: string = '');
    procedure UpdateIdentityOverrideAsync(const AFileName, AMode: string);
    procedure UpdateEffortControl;
    procedure EffortSelected(Sender: TObject);
    procedure TestProfileAsync(const AFileName: string);
    procedure DeepTestProfileAsync(const AFileName: string);
    procedure FetchDiagnosticsAsync;
    procedure StartStopAsync(const AStart: Boolean);
    function EffortCaption(const AValue: string): string;
    function DeepCheckStatusCaption(const AStatus: string): string;
    function ModelMatchCaption(const AModelMatch, AConfiguredModel,
      AReportedModel: string): string;
    function FormatReloadError(const ARawError: string): string;
    procedure ApplyStatusSnapshot(const ASnapshot: TStatusSnapshot;
      const AQuiet: Boolean);
    procedure FillProfileList(const ARows: TArray<TProfileRow>);
    procedure AdjustProfileColumns;
    procedure SetBridgeState(const AOnline: Boolean; const ADetail: string);
    function NewHttpClient(const AResponseTimeout: Integer): THTTPClient;
    function GetJsonWith(AClient: THTTPClient; const APath: string): TJSONObject;
    function PostJsonWith(AClient: THTTPClient; const APath,
      AJson: string): TJSONObject;
    function JsonText(AObject: TJSONObject; const AName: string): string;
    function JsonBool(AObject: TJSONObject; const AName: string): Boolean;
    function ProbeStageName(const AStage: string): string;
    function ProbeTransportName(const ATransport: string): string;
    function LocalizeProbeMessage(const AMessage: string): string;
    function ProbeSuccessSummary(const ATransport, AUpstreamStatus,
      ARawMessage: string): string;
    function ProbeNetworkSummary(const AProxyMode, AProxyUrl,
      AResponseHeadersMs, AFirstByteMs, AResponseBodyMs,
      ATotalMs: string): string;
    function FindBridgeRoot: string;
    function ResolveBridgeUrl: string;
    function ReadLocalAuthToken: string;
    function LocalAuthTokenPath: string;
    function ReadStateListen(const AStatePath: string): string;
    function ReadServiceStateFilePath: string;
    function ReadServiceEnvironmentValue(const AName: string): string;
    function RunPowerShellScript(const AScriptPath: string): Cardinal;
  protected
    procedure DoClose(var Action: TCloseAction); override;
  public
    constructor Create(AOwner: TComponent); override;
    destructor Destroy; override;
  end;

var
  MainForm: TMainForm;

implementation

const
  DEFAULT_BRIDGE_URL = 'http://127.0.0.1:18787';
  STATUS_RESPONSE_TIMEOUT_MS = 4000;
  ACTION_RESPONSE_TIMEOUT_MS = 30000;
  // 桥接器侧探测对 Astra xhigh/max 放宽至 90 秒，深度测试整体上限 240 秒，客户端留足余量。
  PROBE_RESPONSE_TIMEOUT_MS = 105000;
  DEEP_PROBE_RESPONSE_TIMEOUT_MS = 260000;
  SCRIPT_PROCESS_TIMEOUT_MS = 5 * 60 * 1000;
  LOG_MAX_LINES = 500;
  EFFORT_VALUES: array[0..6] of string = ('default', 'none', 'low', 'medium', 'high', 'xhigh', 'max');
  EFFORT_CAPTIONS: array[0..6] of string = ('模型默认', '关闭思考 (none)', '低 (low)', '中 (medium)', '高 (high)', '极高 (xhigh)', '最高 (max)');
  DWMWA_WINDOW_CORNER_PREFERENCE = 33;
  DWMWCP_ROUND = 2;

type
  TDwmSetWindowAttribute = function(
    hWnd: HWND;
    dwAttribute: DWORD;
    pvAttribute: Pointer;
    cbAttribute: DWORD
  ): HRESULT; stdcall;

constructor TMainForm.Create(AOwner: TComponent);
var
  LStage: string;
begin
  LStage := '创建 VCL 窗口';
  try
    inherited CreateNew(AOwner);
    LStage := '设置窗口属性';
    Caption := 'Claude Code 模型中心';
    Width := 1020;
    Height := 940;
    Position := poScreenCenter;
    Constraints.MinWidth := 900;
    Constraints.MinHeight := 820;
    Color := $00F5F5F5;
    Font.Name := 'Segoe UI';
    Font.Size := 10;
    DoubleBuffered := True;
    Icon.Assign(Application.Icon);

    LStage := '创建配置列表';
    FBridgeRoot := FindBridgeRoot;
    FBridgeUrl := ResolveBridgeUrl;
    FLocalAuthToken := ReadLocalAuthToken;

    LStage := '创建界面控件';
    BuildUi;
    OnShow := FormShown;
    OnResize := FormResize;
  except
    on E: Exception do
      raise Exception.Create(
        'TMainForm.Create/' + LStage + ': ' + E.ClassName + ': ' + E.Message
      );
  end;
end;

destructor TMainForm.Destroy;
begin
  FPollTimer.Enabled := False;
  inherited;
end;

procedure TMainForm.BuildUi;
var
  LColumn: TListColumn;
begin
  FTopPanel := TPanel.Create(Self);
  FTopPanel.Parent := Self;
  FTopPanel.Align := alTop;
  FTopPanel.Height := 164;
  FTopPanel.BevelOuter := bvNone;
  FTopPanel.Color := clWhite;
  FTopPanel.ParentBackground := False;

  FAccentPanel := TPanel.Create(Self);
  FAccentPanel.Parent := FTopPanel;
  FAccentPanel.Align := alTop;
  FAccentPanel.Height := 4;
  FAccentPanel.BevelOuter := bvNone;
  FAccentPanel.Color := $00D47800;
  FAccentPanel.ParentBackground := False;

  FTitleLabel := TLabel.Create(Self);
  FTitleLabel.Parent := FTopPanel;
  FTitleLabel.SetBounds(24, 20, 430, 34);
  FTitleLabel.Caption := 'Claude Code 模型中心';
  FTitleLabel.Font.Name := 'Segoe UI';
  FTitleLabel.Font.Size := 18;
  FTitleLabel.Font.Style := [fsBold];
  FTitleLabel.Font.Color := $00242424;

  FHintLabel := TLabel.Create(Self);
  FHintLabel.Parent := FTopPanel;
  FHintLabel.SetBounds(25, 57, 500, 22);
  FHintLabel.Caption := '统一管理模型路由、Provider 配置和桥接服务';
  FHintLabel.Font.Name := 'Segoe UI';
  FHintLabel.Font.Color := $00606060;

  FStatusPanel := TPanel.Create(Self);
  FStatusPanel.Parent := FTopPanel;
  FStatusPanel.SetBounds(24, 91, 430, 56);
  FStatusPanel.BevelOuter := bvNone;
  FStatusPanel.Color := $00F2F2F2;
  FStatusPanel.ParentBackground := False;

  FStatusDotLabel := TLabel.Create(Self);
  FStatusDotLabel.Parent := FStatusPanel;
  FStatusDotLabel.SetBounds(16, 14, 20, 24);
  FStatusDotLabel.Caption := '●';
  FStatusDotLabel.Font.Name := 'Segoe UI Symbol';
  FStatusDotLabel.Font.Size := 11;
  FStatusDotLabel.Font.Color := $00707070;

  FStatusLabel := TLabel.Create(Self);
  FStatusLabel.Parent := FStatusPanel;
  FStatusLabel.SetBounds(43, 8, 360, 22);
  FStatusLabel.Caption := '桥接器：检查中';
  FStatusLabel.Font.Name := 'Segoe UI';
  FStatusLabel.Font.Style := [fsBold];
  FStatusLabel.Font.Color := $00404040;

  FCurrentModelLabel := TLabel.Create(Self);
  FCurrentModelLabel.Parent := FStatusPanel;
  FCurrentModelLabel.SetBounds(43, 30, 360, 20);
  FCurrentModelLabel.Caption := '当前模型：-';
  FCurrentModelLabel.Font.Name := 'Segoe UI';
  FCurrentModelLabel.Font.Color := $00606060;

  FRefreshButton := TButton.Create(Self);
  FRefreshButton.Parent := FTopPanel;
  FRefreshButton.SetBounds(572, 24, 96, 34);
  FRefreshButton.Caption := '刷新配置';
  FRefreshButton.OnClick := RefreshClick;

  FSwitchButton := TButton.Create(Self);
  FSwitchButton.Parent := FTopPanel;
  FSwitchButton.SetBounds(676, 24, 132, 34);
  FSwitchButton.Caption := '切换选中模型';
  FSwitchButton.Default := True;
  FSwitchButton.OnClick := SwitchClick;

  FStartButton := TButton.Create(Self);
  FStartButton.Parent := FTopPanel;
  FStartButton.SetBounds(816, 24, 86, 34);
  FStartButton.Caption := '启动服务';
  FStartButton.OnClick := StartClick;

  FStopButton := TButton.Create(Self);
  FStopButton.Parent := FTopPanel;
  FStopButton.SetBounds(910, 24, 86, 34);
  FStopButton.Caption := '停止服务';
  FStopButton.OnClick := StopClick;

  FStatusBar := TStatusBar.Create(Self);
  FStatusBar.Parent := Self;
  FStatusBar.Align := alBottom;
  FStatusBar.Height := 28;
  FStatusBar.SimplePanel := False;
  FStatusBar.Panels.Add;
  FStatusBar.Panels.Add;
  FStatusBar.Panels.Add;
  FStatusBar.Panels[0].Text := '桥接地址：' + FBridgeUrl;
  FStatusBar.Panels[1].Text :=
    '配置目录：%USERPROFILE%\.claude\bridge-providers';
  FStatusBar.Font.Name := 'Segoe UI';

  FContentPanel := TPanel.Create(Self);
  FContentPanel.Parent := Self;
  FContentPanel.Align := alClient;
  FContentPanel.BevelOuter := bvNone;
  FContentPanel.Color := $00F5F5F5;
  FContentPanel.ParentBackground := False;
  FContentPanel.Padding.SetBounds(16, 14, 16, 14);

  FLogPanel := TPanel.Create(Self);
  FLogPanel.Parent := FContentPanel;
  FLogPanel.Align := alBottom;
  FLogPanel.AlignWithMargins := True;
  FLogPanel.Margins.SetBounds(0, 12, 0, 0);
  FLogPanel.Height := 126;
  FLogPanel.Constraints.MinHeight := FLogPanel.Height;
  FLogPanel.BevelOuter := bvNone;
  FLogPanel.Color := clWhite;
  FLogPanel.ParentBackground := False;
  FLogPanel.Padding.SetBounds(16, 40, 16, 12);

  FLogTitleLabel := TLabel.Create(Self);
  FLogTitleLabel.Parent := FLogPanel;
  FLogTitleLabel.SetBounds(16, 12, 300, 22);
  FLogTitleLabel.Caption := '运行记录';
  FLogTitleLabel.Font.Name := 'Segoe UI';
  FLogTitleLabel.Font.Style := [fsBold];
  FLogTitleLabel.Font.Color := $00303030;

  FLogMemo := TMemo.Create(Self);
  FLogMemo.Parent := FLogPanel;
  FLogMemo.Align := alClient;
  FLogMemo.BorderStyle := bsNone;
  FLogMemo.Color := $00FAFAFA;
  FLogMemo.ReadOnly := True;
  FLogMemo.ScrollBars := ssVertical;
  FLogMemo.Font.Name := 'Cascadia Mono';
  FLogMemo.Font.Size := 9;

  FLogSplitter := TSplitter.Create(Self);
  FLogSplitter.Parent := FContentPanel;
  FLogSplitter.Align := alBottom;
  FLogSplitter.Height := 5;
  FLogSplitter.Color := $00F5F5F5;
  FLogSplitter.Cursor := crSizeNS;
  FLogSplitter.MinSize := FLogPanel.Height;

  FListPanel := TPanel.Create(Self);
  FListPanel.Parent := FContentPanel;
  FListPanel.Align := alClient;
  FListPanel.BevelOuter := bvNone;
  FListPanel.Color := clWhite;
  FListPanel.ParentBackground := False;
  FListPanel.Padding.SetBounds(16, 118, 16, 12);

  FListTitleLabel := TLabel.Create(Self);
  FListTitleLabel.Parent := FListPanel;
  FListTitleLabel.SetBounds(16, 12, 220, 24);
  FListTitleLabel.Caption := '可用模型';
  FListTitleLabel.Font.Name := 'Segoe UI';
  FListTitleLabel.Font.Size := 11;
  FListTitleLabel.Font.Style := [fsBold];
  FListTitleLabel.Font.Color := $00242424;

  FListHintLabel := TLabel.Create(Self);
  FListHintLabel.Parent := FListPanel;
  FListHintLabel.SetBounds(146, 15, 340, 20);
  FListHintLabel.Caption := '双击模型即可切换，下一请求生效';
  FListHintLabel.Font.Name := 'Segoe UI';
  FListHintLabel.Font.Color := $00606060;

  FTestButton := TButton.Create(Self);
  FTestButton.Parent := FListPanel;
  FTestButton.SetBounds(844, 9, 112, 32);
  FTestButton.Caption := '测试选中模型';
  FTestButton.Enabled := False;
  FTestButton.OnClick := TestSelectedClick;

  FTestResultLabel := TLabel.Create(Self);
  FTestResultLabel.Parent := FListPanel;
  FTestResultLabel.SetBounds(500, 15, 230, 20);
  FTestResultLabel.Caption := '';
  FTestResultLabel.Font.Name := 'Segoe UI';
  FTestResultLabel.Font.Size := 10;
  FTestResultLabel.Font.Color := $00606060;
  FTestResultLabel.AutoSize := False;

  FEffortLabel := TLabel.Create(Self);
  FEffortLabel.Parent := FListPanel;
  FEffortLabel.SetBounds(16, 53, 210, 20);
  FEffortLabel.Caption := '推理档位';
  FEffortBox := TComboBox.Create(Self);
  FEffortBox.Parent := FListPanel;
  FEffortBox.SetBounds(230, 49, 158, 28);
  FEffortBox.Style := csDropDownList;
  FEffortBox.Enabled := False;
  FEffortBox.OnSelect := EffortSelected;
  FEffortLabel.FocusControl := FEffortBox;

  FIdentityLabel := TLabel.Create(Self);
  FIdentityLabel.Parent := FListPanel;
  FIdentityLabel.SetBounds(16, 87, 250, 20);
  FIdentityLabel.Caption := '身份覆盖：-';
  FIdentityBox := TComboBox.Create(Self);
  FIdentityBox.Parent := FListPanel;
  FIdentityBox.SetBounds(272, 83, 204, 28);
  FIdentityBox.Style := csDropDownList;
  FIdentityBox.Enabled := False;
  FIdentityBox.OnSelect := IdentityOverrideSelected;
  FIdentityLabel.FocusControl := FIdentityBox;

  FDeepTestButton := TButton.Create(Self);
  FDeepTestButton.Parent := FListPanel;
  FDeepTestButton.SetBounds(724, 47, 112, 30);
  FDeepTestButton.Caption := '深度兼容测试';
  FDeepTestButton.Enabled := False;
  FDeepTestButton.OnClick := DeepTestClick;

  FDiagButton := TButton.Create(Self);
  FDiagButton.Parent := FListPanel;
  FDiagButton.SetBounds(624, 47, 92, 30);
  FDiagButton.Caption := '运行诊断';
  FDiagButton.Enabled := False;
  FDiagButton.OnClick := DiagClick;

  FProfileList := TListView.Create(Self);
  FProfileList.Parent := FListPanel;
  FProfileList.Align := alClient;
  FProfileList.ViewStyle := vsReport;
  FProfileList.BorderStyle := bsNone;
  FProfileList.ReadOnly := True;
  FProfileList.RowSelect := True;
  FProfileList.HideSelection := False;
  FProfileList.GridLines := False;
  FProfileList.OnDblClick := ProfileDblClick;
  FProfileList.OnSelectItem := ListSelectItem;
  FProfileList.Font.Name := 'Segoe UI';
  FProfileList.Font.Size := 10;

  LColumn := FProfileList.Columns.Add;
  LColumn.Caption := '模型';
  LColumn.Width := 205;
  LColumn := FProfileList.Columns.Add;
  LColumn.Caption := '服务地址';
  LColumn.Width := 285;
  LColumn := FProfileList.Columns.Add;
  LColumn.Caption := '代理';
  LColumn.Width := 140;
  LColumn := FProfileList.Columns.Add;
  LColumn.Caption := '路由';
  LColumn.Width := 105;
  LColumn := FProfileList.Columns.Add;
  LColumn.Caption := '配置文件';
  LColumn.Width := 165;

  FPollTimer := TTimer.Create(Self);
  FPollTimer.Interval := 3000;
  FPollTimer.Enabled := False;
  FPollTimer.OnTimer := PollTimer;
end;

procedure TMainForm.FormShown(Sender: TObject);
var
  LStage: string;
begin
  LStage := '记录桥接器目录';
  try
    FormResize(Self);
    ApplyWindowsAppearance;
    AppendLog('桥接器目录：' + FBridgeRoot);
    AppendLog('桥接地址：' + FBridgeUrl);
    LStage := '读取桥接器状态';
    RefreshStatusAsync(False);
    LStage := '启动状态轮询';
    FPollTimer.Enabled := True;
  except
    on E: Exception do
    begin
      MessageDlg(
        'GUI 初始化失败：' + LStage + sLineBreak + E.ClassName + ': ' + E.Message,
        mtError,
        [mbOK],
        0
      );
    end;
  end;
end;

procedure TMainForm.FormResize(Sender: TObject);
const
  CONTROL_GAP = 8;
  EDGE_MARGIN = 24;
begin
  if Assigned(FStopButton) and Assigned(FTopPanel) then
  begin
    FStopButton.Left :=
      FTopPanel.ClientWidth - EDGE_MARGIN - FStopButton.Width;
    FStartButton.Left :=
      FStopButton.Left - CONTROL_GAP - FStartButton.Width;
    FSwitchButton.Left :=
      FStartButton.Left - CONTROL_GAP - FSwitchButton.Width;
    FRefreshButton.Left :=
      FSwitchButton.Left - CONTROL_GAP - FRefreshButton.Width;
  end;

  if Assigned(FStatusBar) then
  begin
    FStatusBar.Panels[0].Width := FStatusBar.ClientWidth * 2 div 5;
    FStatusBar.Panels[1].Width := FStatusBar.ClientWidth * 3 div 10;
  end;

  if Assigned(FTestButton) and Assigned(FTestResultLabel) and
     Assigned(FListPanel) then
  begin
    FTestButton.Left :=
      FListPanel.ClientWidth - 16 - FTestButton.Width;
    FTestResultLabel.Left :=
      FTestButton.Left - CONTROL_GAP - FTestResultLabel.Width;
    if Assigned(FDeepTestButton) and Assigned(FDiagButton) then
    begin
      FDeepTestButton.Left :=
        FListPanel.ClientWidth - 16 - FDeepTestButton.Width;
      FDiagButton.Left :=
        FDeepTestButton.Left - CONTROL_GAP - FDiagButton.Width;
    end;
  end;

  AdjustProfileColumns;
end;

procedure TMainForm.AdjustProfileColumns;
var
  LTotal: Integer;
  LModel: Integer;
  LUrl: Integer;
  LProxy: Integer;
  LRoute: Integer;
begin
  if not Assigned(FProfileList) or not FProfileList.HandleAllocated then
    Exit;
  LTotal := FProfileList.ClientWidth - GetSystemMetrics(SM_CXVSCROLL) - 4;
  if LTotal < 500 then
    Exit;
  LModel := Max(170, LTotal * 22 div 100);
  LUrl := Max(230, LTotal * 30 div 100);
  LProxy := Max(80, LTotal * 10 div 100);
  LRoute := Max(100, LTotal * 12 div 100);
  FProfileList.Columns[0].Width := LModel;
  FProfileList.Columns[1].Width := LUrl;
  FProfileList.Columns[2].Width := LProxy;
  FProfileList.Columns[3].Width := LRoute;
  FProfileList.Columns[4].Width :=
    Max(140, LTotal - LModel - LUrl - LProxy - LRoute);
end;

procedure TMainForm.ApplyWindowsAppearance;
var
  LDwmApi: HMODULE;
  LDwmSetWindowAttribute: TDwmSetWindowAttribute;
  LCornerPreference: Integer;
begin
  SetWindowTheme(FProfileList.Handle, 'Explorer', nil);
  SendMessage(
    FProfileList.Handle,
    LVM_SETEXTENDEDLISTVIEWSTYLE,
    LVS_EX_DOUBLEBUFFER,
    LVS_EX_DOUBLEBUFFER
  );

  LDwmApi := LoadLibrary('dwmapi.dll');
  if LDwmApi = 0 then
    Exit;
  try
    LDwmSetWindowAttribute := TDwmSetWindowAttribute(
      GetProcAddress(LDwmApi, PAnsiChar(AnsiString('DwmSetWindowAttribute')))
    );
    if Assigned(LDwmSetWindowAttribute) then
    begin
      LCornerPreference := DWMWCP_ROUND;
      LDwmSetWindowAttribute(
        Handle,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        @LCornerPreference,
        SizeOf(LCornerPreference)
      );
    end;
  finally
    FreeLibrary(LDwmApi);
  end;
end;

procedure TMainForm.DoClose(var Action: TCloseAction);
begin
  FClosing := True;
  FPollTimer.Enabled := False;
  if FWorkerCount > 0 then
  begin
    Enabled := False;
    FStatusBar.Panels[0].Text := '正在等待后台操作结束...';
    Action := caNone;
    Exit;
  end;
  Action := caFree;
  Application.Terminate;
end;

procedure TMainForm.AppendLog(const AText: string);
begin
  FLogMemo.Lines.BeginUpdate;
  try
    FLogMemo.Lines.Add(FormatDateTime('hh:nn:ss', Now) + '  ' + AText);
    while FLogMemo.Lines.Count > LOG_MAX_LINES do
      FLogMemo.Lines.Delete(0);
    FLogMemo.SelStart := Length(FLogMemo.Text);
    FLogMemo.Perform(EM_SCROLLCARET, 0, 0);
  finally
    FLogMemo.Lines.EndUpdate;
  end;
end;

procedure TMainForm.QueueToMain(const AProc: TProc);
var
  LQueued: TThreadProcedure;
begin
  LQueued :=
    procedure
    begin
      try
        if not FClosing then
          AProc();
      finally
        if FWorkerCount > 0 then
          Dec(FWorkerCount);
        if FClosing and (FWorkerCount = 0) and HandleAllocated then
          PostMessage(Handle, WM_CLOSE, 0, 0);
      end;
    end;
  TThread.Queue(nil, LQueued);
end;

function TMainForm.NewHttpClient(const AResponseTimeout: Integer): THTTPClient;
begin
  Result := THTTPClient.Create;
  Result.ConnectionTimeout := 2000;
  Result.ResponseTimeout := AResponseTimeout;
end;

function TMainForm.JsonText(AObject: TJSONObject; const AName: string): string;
var
  LValue: TJSONValue;
begin
  Result := '';
  if not Assigned(AObject) then
    Exit;
  LValue := AObject.Values[AName];
  if not Assigned(LValue) or (LValue is TJSONNull) then
    Exit;
  Result := LValue.Value;
end;

function TMainForm.JsonBool(AObject: TJSONObject; const AName: string): Boolean;
begin
  Result := SameText(JsonText(AObject, AName), 'true');
end;

function TMainForm.GetJsonWith(AClient: THTTPClient; const APath: string): TJSONObject;
var
  LHeaders: TNetHeaders;
  LResponse: IHTTPResponse;
  LValue: TJSONValue;
begin
  SetLength(LHeaders, 1);
  LHeaders[0].Name := 'Authorization';
  LHeaders[0].Value := 'Bearer ' + FLocalAuthToken;
  LResponse := AClient.Get(FBridgeUrl + APath, nil, LHeaders);
  if LResponse.StatusCode <> 200 then
    raise Exception.CreateFmt('HTTP %d: %s', [
      LResponse.StatusCode,
      LResponse.ContentAsString(TEncoding.UTF8)
    ]);
  LValue := TJSONObject.ParseJSONValue(
    LResponse.ContentAsString(TEncoding.UTF8)
  );
  if not (LValue is TJSONObject) then
  begin
    LValue.Free;
    raise Exception.Create('桥接器返回了无效 JSON');
  end;
  Result := TJSONObject(LValue);
end;

function TMainForm.PostJsonWith(AClient: THTTPClient; const APath,
  AJson: string): TJSONObject;
var
  LHeaders: TNetHeaders;
  LResponse: IHTTPResponse;
  LStream: TStringStream;
  LValue: TJSONValue;
begin
  SetLength(LHeaders, 2);
  LHeaders[0].Name := 'Content-Type';
  LHeaders[0].Value := 'application/json';
  LHeaders[1].Name := 'Authorization';
  LHeaders[1].Value := 'Bearer ' + FLocalAuthToken;
  LStream := TStringStream.Create(AJson, TEncoding.UTF8);
  try
    LResponse := AClient.Post(
      FBridgeUrl + APath,
      LStream,
      nil,
      LHeaders
    );
  finally
    LStream.Free;
  end;
  if LResponse.StatusCode <> 200 then
    raise Exception.CreateFmt('HTTP %d: %s', [
      LResponse.StatusCode,
      LResponse.ContentAsString(TEncoding.UTF8)
    ]);
  LValue := TJSONObject.ParseJSONValue(
    LResponse.ContentAsString(TEncoding.UTF8)
  );
  if not (LValue is TJSONObject) then
  begin
    LValue.Free;
    raise Exception.Create('桥接器返回了无效 JSON');
  end;
  Result := TJSONObject(LValue);
end;

function TMainForm.ReadStateListen(const AStatePath: string): string;
var
  LValue: TJSONValue;
begin
  Result := '';
  if (AStatePath = '') or not FileExists(AStatePath) then
    Exit;
  LValue := TJSONObject.ParseJSONValue(TFile.ReadAllText(AStatePath));
  if LValue is TJSONObject then
    Result := JsonText(TJSONObject(LValue), 'listen');
  LValue.Free;
  if Result <> '' then
    Result := 'http://' + Result;
end;

function TMainForm.ReadServiceStateFilePath: string;
begin
  Result := ReadServiceEnvironmentValue('GEMINI_BRIDGE_STATE_FILE');
end;

function TMainForm.ReadServiceEnvironmentValue(const AName: string): string;
var
  LKey: HKEY;
  LValueType: DWORD;
  LSize: DWORD;
  LBuffer: TBytes;
  LText: string;
  LPart: string;
begin
  Result := '';
  if RegOpenKeyEx(
    HKEY_LOCAL_MACHINE,
    'SYSTEM\CurrentControlSet\Services\ClaudeCodeBridge',
    0,
    KEY_READ,
    LKey
  ) <> ERROR_SUCCESS then
    Exit;
  try
    LSize := 0;
    if RegQueryValueEx(LKey, 'Environment', nil, @LValueType, nil, @LSize) <>
      ERROR_SUCCESS then
      Exit;
    if (LValueType <> REG_MULTI_SZ) or (LSize = 0) then
      Exit;
    SetLength(LBuffer, LSize);
    if RegQueryValueEx(LKey, 'Environment', nil, @LValueType, @LBuffer[0],
      @LSize) <> ERROR_SUCCESS then
      Exit;
    LText := TEncoding.Unicode.GetString(LBuffer);
    for LPart in LText.Split([#0]) do
      if LPart.StartsWith(AName + '=', True) then
        Exit(LPart.Substring(Length(AName) + 1));
  finally
    RegCloseKey(LKey);
  end;
end;

function TMainForm.ReadLocalAuthToken: string;
begin
  if not FileExists(LocalAuthTokenPath) then
    raise Exception.Create('找不到桥接器本地认证令牌，请重新运行安装程序');
  Result := Trim(TFile.ReadAllText(LocalAuthTokenPath, TEncoding.UTF8));
  if Length(Result) < 32 then
    raise Exception.Create('桥接器本地认证令牌无效，请重新运行安装程序');
end;

function TMainForm.LocalAuthTokenPath: string;
var
  LProgramData: string;
begin
  Result := GetEnvironmentVariable('GEMINI_BRIDGE_LOCAL_TOKEN_FILE');
  if Result <> '' then
    Exit;
  Result := ReadServiceEnvironmentValue('GEMINI_BRIDGE_LOCAL_TOKEN_FILE');
  if Result <> '' then
    Exit;
  LProgramData := GetEnvironmentVariable('ProgramData');
  if LProgramData = '' then
    raise Exception.Create('无法定位 ProgramData，不能读取桥接器本地认证令牌');
  Result := TPath.Combine(
    TPath.Combine(LProgramData, 'ClaudeCodeBridge'),
    'local-auth-token'
  );
  if not FileExists(Result) then
    Result := TPath.Combine(FBridgeRoot, 'service\local-auth-token');
  if not FileExists(Result) then
    Result := TPath.Combine(FBridgeRoot, 'target\local-auth-token');
end;

function TMainForm.ResolveBridgeUrl: string;
var
  LStatePath: string;
  LListenUrl: string;
begin
  Result := DEFAULT_BRIDGE_URL;
  try
    LStatePath := GetEnvironmentVariable('GEMINI_BRIDGE_STATE_FILE');
    if LStatePath = '' then
      LStatePath := ReadServiceStateFilePath;
    if LStatePath = '' then
      LStatePath := FBridgeRoot + '\bridge-state.json';
    LListenUrl := ReadStateListen(LStatePath);
    if (LListenUrl = '') and
       (not SameText(LStatePath, FBridgeRoot + '\bridge-state.json')) then
      Exit;
    if LListenUrl <> '' then
      Result := LListenUrl;
  except
    Result := DEFAULT_BRIDGE_URL;
  end;
end;

procedure TMainForm.SetBusy(const ABusy: Boolean);
begin
  FBusy := ABusy;
  if ABusy then
  begin
    FRefreshButton.Enabled := False;
    FProfileList.Enabled := False;
    FSwitchButton.Enabled := False;
    FTestButton.Enabled := False;
    FStartButton.Enabled := False;
    FStopButton.Enabled := False;
    Screen.Cursor := crHourGlass;
  end
  else
  begin
    Screen.Cursor := crDefault;
    FRefreshButton.Enabled := True;
    FProfileList.Enabled := True;
    // 探测在途时保持“测试”按钮禁用，防止重复探测。
    FTestButton.Enabled := (FStatusLabel.Tag = 1) and not FTestInFlight;
    RefreshStatusAsync(True);
  end;
  UpdateEffortControl;
end;

procedure TMainForm.SetBridgeState(
  const AOnline: Boolean;
  const ADetail: string
);
begin
  if AOnline then
  begin
    FStatusLabel.Caption := '桥接器：运行中';
    FStatusLabel.Font.Color := $00106410;
    FStatusDotLabel.Font.Color := $00107C10;
    FStatusPanel.Color := $00ECF6E9;
    FStatusLabel.Tag := 1;
    FSwitchButton.Enabled := True;
    // 探测在途时“测试”按钮保持禁用。
    FTestButton.Enabled := not FTestInFlight;
    FStopButton.Enabled := True;
    FStartButton.Enabled := False;
  end
  else
  begin
    FStatusLabel.Caption := '桥接器：未运行';
    FStatusLabel.Font.Color := $001C2BC4;
    FStatusDotLabel.Font.Color := $001C2BC4;
    FStatusPanel.Color := $00EDEFFB;
    FStatusLabel.Tag := 0;
    FCurrentModelLabel.Caption := '当前模型：-';
    FSwitchButton.Enabled := False;
    FTestButton.Enabled := False;
    FStopButton.Enabled := False;
    FStartButton.Enabled := True;
  end;
  if FBusy then
  begin
    FRefreshButton.Enabled := False;
    FSwitchButton.Enabled := False;
    FTestButton.Enabled := False;
    FStartButton.Enabled := False;
    FStopButton.Enabled := False;
  end;
  UpdateEffortControl;
  FStatusBar.Panels[0].Text := ADetail;
end;

procedure TMainForm.RefreshStatusAsync(const AQuiet: Boolean);
var
  LGen: Int64;
begin
  if FClosing or FStatusInFlight then
    Exit;
  FStatusInFlight := True;
  Inc(FStatusGen);
  LGen := FStatusGen;
  Inc(FWorkerCount);
  TThread.CreateAnonymousThread(
    procedure
    var
      LClient: THTTPClient;
      LJson: TJSONObject;
      LProfile: TJSONObject;
      LIssue: TJSONObject;
      LSnapshot: TStatusSnapshot;
    begin
      LSnapshot := Default(TStatusSnapshot);
      try
        LClient := NewHttpClient(STATUS_RESPONSE_TIMEOUT_MS);
        try
          LJson := GetJsonWith(LClient, '/admin/status');
          try
            LSnapshot.Online := True;
            if LJson.Values['active_profile'] is TJSONObject then
            begin
              LProfile := TJSONObject(LJson.Values['active_profile']);
              LSnapshot.HasProfile := True;
              LSnapshot.Model := JsonText(LProfile, 'model');
              LSnapshot.Effort := JsonText(LProfile, 'reasoning_effort');
              LSnapshot.FileName := JsonText(LProfile, 'file');
            end;
            if LJson.Values['active_profile_issue'] is TJSONObject then
            begin
              LIssue := TJSONObject(LJson.Values['active_profile_issue']);
              LSnapshot.ActiveIssueCode := JsonText(LIssue, 'code');
              LSnapshot.ActiveIssueRequestedFile := JsonText(LIssue, 'requested_file');
              LSnapshot.ActiveIssueMessage := JsonText(LIssue, 'message');
            end;
            if LJson.Values['failed_profiles'] is TJSONArray then
            begin
              var LFailedArr := TJSONArray(LJson.Values['failed_profiles']);
              var LParts: TArray<string>;
              SetLength(LParts, LFailedArr.Count);
              for var FIdx := 0 to LFailedArr.Count - 1 do
              begin
                if LFailedArr.Items[FIdx] is TJSONObject then
                begin
                  var LFailObj := TJSONObject(LFailedArr.Items[FIdx]);
                  LParts[FIdx] := JsonText(LFailObj, 'file') + '（' +
                    JsonText(LFailObj, 'error') + '）';
                end;
              end;
              LSnapshot.FailedProfilesSummary := string.Join('；', LParts);
            end;
            LSnapshot.Stamp := JsonText(LJson, 'config_stamp');
            if LSnapshot.Stamp = '' then
              LSnapshot.Stamp := JsonText(LJson, 'settings_stamp');
            LSnapshot.SettingsDir := JsonText(LJson, 'providers_dir');
            if LSnapshot.SettingsDir = '' then
              LSnapshot.SettingsDir := JsonText(LJson, 'settings_dir');
          finally
            LJson.Free;
          end;
        finally
          LClient.Free;
        end;
      except
        on E: Exception do
        begin
          LSnapshot.Online := False;
          LSnapshot.Detail := E.Message;
        end;
      end;
      QueueToMain(
        procedure
        begin
          FStatusInFlight := False;
          if LGen = FStatusGen then
            ApplyStatusSnapshot(LSnapshot, AQuiet);
        end);
    end).Start;
end;

function TMainForm.EffortCaption(const AValue: string): string;
var
  J: Integer;
begin
  Result := AValue;
  for J := Low(EFFORT_VALUES) to High(EFFORT_VALUES) do
    if SameText(AValue, EFFORT_VALUES[J]) then
      Exit(EFFORT_CAPTIONS[J]);
end;

function TMainForm.DeepCheckStatusCaption(const AStatus: string): string;
begin
  if SameText(AStatus, 'passed') or SameText(AStatus, 'ok') then Result := '通过'
  else if SameText(AStatus, 'degraded') then Result := '降级'
  else if SameText(AStatus, 'timeout') then Result := '超时'
  else if SameText(AStatus, 'failed') or SameText(AStatus, 'error') then Result := '失败'
  else if SameText(AStatus, 'skipped') then Result := '跳过'
  else if SameText(AStatus, 'unverified') then Result := '未验证'
  else Result := AStatus;
end;

function TMainForm.ModelMatchCaption(const AModelMatch, AConfiguredModel,
  AReportedModel: string): string;
var
  LReported: string;
begin
  if AReportedModel <> '' then
    LReported := AReportedModel
  else
    LReported := '未报告';
  if SameText(AModelMatch, 'unreported') then
    Result := Format('配置=%s，上游报告=未报告（模型标识未验证）', [AConfiguredModel])
  else if SameText(AModelMatch, 'unexpected_substitution') then
    Result := Format('配置=%s，上游报告=%s（模型不匹配）', [AConfiguredModel, LReported])
  else if SameText(AModelMatch, 'snapshot_or_alias') then
    Result := Format('配置=%s，上游报告=%s（快照或别名，仅说明返回标识一致）', [AConfiguredModel, LReported])
  else if SameText(AModelMatch, 'exact') then
    Result := Format('配置=%s，上游报告=%s（标识一致，仅说明返回标识一致）', [AConfiguredModel, LReported])
  else
    Result := Format('配置=%s，上游报告=%s', [AConfiguredModel, LReported]);
end;

function TMainForm.FormatReloadError(const ARawError: string): string;
var
  LPos: Integer;
  LBody: string;
  LVal: TJSONValue;
  LObj: TJSONObject;
  LFailedFile, LReason, LCurFile, LCurModel, LRemediation, LErrText: string;
begin
  Result := ARawError;
  LPos := Pos('{', ARawError);
  if LPos <= 0 then
    Exit;
  LBody := Copy(ARawError, LPos, MaxInt);
  LVal := TJSONObject.ParseJSONValue(LBody);
  if not (LVal is TJSONObject) then
  begin
    LVal.Free;
    Exit;
  end;
  LObj := TJSONObject(LVal);
  try
    LFailedFile := JsonText(LObj, 'failed_file');
    LReason := JsonText(LObj, 'reason');
    LCurFile := JsonText(LObj, 'current_active_profile');
    LCurModel := JsonText(LObj, 'current_active_model');
    LRemediation := JsonText(LObj, 'remediation');
    LErrText := JsonText(LObj, 'error');
    if (LFailedFile <> '') or (LReason <> '') or (LCurFile <> '') then
    begin
      Result := '';
      if LFailedFile <> '' then
        Result := Result + '损坏配置文件：' + LFailedFile + sLineBreak;
      if LReason <> '' then
        Result := Result + '错误原因：' + LReason + sLineBreak
      else if LErrText <> '' then
        Result := Result + '错误原因：' + LErrText + sLineBreak;
      if LCurFile <> '' then
      begin
        if LCurModel <> '' then
          Result := Result + Format('当前仍生效配置：%s（%s）', [LCurFile, LCurModel]) + sLineBreak
        else
          Result := Result + '当前仍生效配置：' + LCurFile + sLineBreak;
      end
      else
        Result := Result + '当前仍生效配置：无活动路由（未自动切换）' + sLineBreak;
      if LRemediation <> '' then
        Result := Result + '修复建议：请修复上述 JSON 配置文件或在其中设置 "enabled": false，然后重新点击「刷新配置」。';
      Result := Trim(Result);
    end
    else if LErrText <> '' then
      Result := LErrText;
  finally
    LObj.Free;
  end;
end;

procedure TMainForm.ApplyStatusSnapshot(
  const ASnapshot: TStatusSnapshot;
  const AQuiet: Boolean);
var
  LStampChanged: Boolean;
  LModelCaption: string;
  LWarningText: string;
begin
  if ASnapshot.Online then
  begin
    if ASnapshot.HasProfile then
    begin
      FActiveFile := ASnapshot.FileName;
      FActiveIssueLogged := '';
      LModelCaption := '当前模型：' + ASnapshot.Model;
      if ASnapshot.Effort <> '' then
        LModelCaption := LModelCaption + '（' + EffortCaption(ASnapshot.Effort) + '）';
      FCurrentModelLabel.Caption := LModelCaption;
      if ASnapshot.Detail <> '' then
        SetBridgeState(True, '当前配置：' + ASnapshot.FileName + ' | ' + ASnapshot.Detail)
      else
        SetBridgeState(True, '当前配置：' + ASnapshot.FileName);
    end
    else if (ASnapshot.ActiveIssueCode <> '') and
            not SameText(ASnapshot.ActiveIssueCode, 'no_profiles_available') then
    begin
      FActiveFile := '';
      var LStatusTitle: string;
      var LDetailHint: string;
      var LModelIssue: string;
      if SameText(ASnapshot.ActiveIssueCode, 'active_profile_disabled') then
      begin
        LStatusTitle := '桥接器：原活动配置已禁用（未自动切换）';
        LDetailHint := '警告：原活动配置已设为 enabled=false，已禁止自动切换到其他或历史供应商，请启用或手动选择。';
        LModelIssue := '已禁用配置：' + ASnapshot.ActiveIssueRequestedFile + '（请启用或另选）';
      end
      else if SameText(ASnapshot.ActiveIssueCode, 'active_profile_source_conflict') then
      begin
        LStatusTitle := '桥接器：配置来源冲突（未自动切换）';
        LDetailHint := '警告：原活动原生配置与历史配置存在来源冲突，已禁止自动接管，请恢复原生配置或手动选择。';
        LModelIssue := '来源冲突：' + ASnapshot.ActiveIssueRequestedFile + '（请恢复原生配置或另选）';
      end
      else if SameText(ASnapshot.ActiveIssueCode, 'active_profile_load_failed') then
      begin
        LStatusTitle := '桥接器：原活动配置损坏（未自动切换）';
        LDetailHint := '警告：原活动配置文件加载失败，已禁止自动切换到其他或历史供应商，请修复或手动选择。';
        LModelIssue := '损坏配置：' + ASnapshot.ActiveIssueRequestedFile + '（请修复或另选）';
      end
      else if SameText(ASnapshot.ActiveIssueCode, 'active_profile_ambiguous') then
      begin
        LStatusTitle := '桥接器：原活动配置同名歧义（未自动切换）';
        LDetailHint := '警告：原活动配置匹配多个大小写不同的文件，已禁止自动选择，请手动选择。';
        LModelIssue := '同名歧义：' + ASnapshot.ActiveIssueRequestedFile + '（请手动选择）';
      end
      else if SameText(ASnapshot.ActiveIssueCode, 'state_file_corrupted') then
      begin
        LStatusTitle := '桥接器：状态文件异常（未自动切换）';
        LDetailHint := '警告：bridge-state.json 状态异常，已禁止自动回退到其他供应商，请手动选择。';
        LModelIssue := '状态文件异常，请手动重新选择模型';
      end
      else
      begin
        LStatusTitle := '桥接器：原活动配置不可路由（未自动切换）';
        LDetailHint := '警告：原活动配置不存在或已禁用，已禁止自动切换到其他供应商，请手动选择。';
        if ASnapshot.ActiveIssueRequestedFile <> '' then
          LModelIssue := '失效配置：' + ASnapshot.ActiveIssueRequestedFile + '（请重新选择）'
        else
          LModelIssue := '当前无可用路由，请手动重新选择模型';
      end;
      SetBridgeState(True, LDetailHint);
      FStatusLabel.Caption := LStatusTitle;
      FStatusLabel.Font.Color := $00004C99;
      FStatusDotLabel.Font.Color := $000078D7;
      FStatusPanel.Color := $00E6F4FF;
      FCurrentModelLabel.Caption := LModelIssue;
      FSwitchButton.Enabled := (not FBusy) and (Length(FRows) > 0);
      LWarningText := ASnapshot.ActiveIssueMessage;
      if LWarningText = '' then
        LWarningText := LDetailHint;
      if LWarningText <> FActiveIssueLogged then
      begin
        FActiveIssueLogged := LWarningText;
        AppendLog('警告：' + LWarningText);
      end;
    end
    else
    begin
      FActiveFile := '';
      FActiveIssueLogged := '';
      FCurrentModelLabel.Caption := '当前模型：暂无可用配置';
      SetBridgeState(
        True,
        '桥接器运行中，请在 bridge-providers 目录添加 JSON 配置'
      );
      FSwitchButton.Enabled := False;
    end;
    if ASnapshot.SettingsDir <> '' then
      FStatusBar.Panels[1].Text := '配置目录：' + ASnapshot.SettingsDir;
    if (ASnapshot.FailedProfilesSummary <> '') and
       (ASnapshot.FailedProfilesSummary <> FFailedProfilesLogged) then
    begin
      FFailedProfilesLogged := ASnapshot.FailedProfilesSummary;
      AppendLog('启动跳过无效配置文件（请修复或设 enabled=false）：' + ASnapshot.FailedProfilesSummary);
    end
    else if ASnapshot.FailedProfilesSummary = '' then
      FFailedProfilesLogged := '';
    LStampChanged :=
      (ASnapshot.Stamp <> '') and (ASnapshot.Stamp <> FSettingsStamp);
    if LStampChanged or not FProfilesLoaded then
    begin
      FSettingsStamp := ASnapshot.Stamp;
      StartProfilesRefresh(FProfilesLoaded);
    end;
  end
  else
  begin
    // 服务不可用时清空旧缓存列表与活动标记，避免把离线前状态误认为运行中。
    FActiveFile := '';
    FProfilesLoaded := False;
    FSettingsStamp := '';
    FActiveIssueLogged := '';
    FFailedProfilesLogged := '';
    SetLength(FRows, 0);
    FProfileList.Items.Clear;
    SetBridgeState(False, ASnapshot.Detail);
    if not AQuiet then
      AppendLog('状态检查失败：' + ASnapshot.Detail);
  end;
end;

procedure TMainForm.StartProfilesRefresh(const AQuiet: Boolean);
var
  LGen: Int64;
begin
  if FClosing or FProfilesBusy then
    Exit;
  FProfilesBusy := True;
  Inc(FProfilesGen);
  LGen := FProfilesGen;
  UpdateEffortControl;
  if not AQuiet then
    SetBusy(True);
  Inc(FWorkerCount);
  TThread.CreateAnonymousThread(
    procedure
    var
      LClient: THTTPClient;
      LReload: TJSONObject;
      LJson: TJSONObject;
      LArray: TJSONArray;
      LProfile: TJSONObject;
      LRows: TArray<TProfileRow>;
      LRow: TProfileRow;
      LStamp: string;
      LTransport: string;
      LName: string;
      LReloadError: string;
      LError: string;
      I: Integer;
    begin
      LError := '';
      LReloadError := '';
      try
        LClient := NewHttpClient(ACTION_RESPONSE_TIMEOUT_MS);
        try
          // 重载失败时（例如用户编辑了无效 JSON）保留后端现有有效路由，并继续拉取当前生效列表。
          try
            LReload := PostJsonWith(LClient, '/admin/reload-profiles', '{}');
            LReload.Free;
          except
            on E: Exception do
              LReloadError := E.Message;
          end;
          LJson := GetJsonWith(LClient, '/admin/profiles');
          try
            LArray := LJson.Values['profiles'] as TJSONArray;
            SetLength(LRows, LArray.Count);
            for I := 0 to LArray.Count - 1 do
            begin
              LProfile := LArray.Items[I] as TJSONObject;
              LRow := Default(TProfileRow);
              LRow.RawModel := JsonText(LProfile, 'model');
              LRow.Model := LRow.RawModel;
              LName := JsonText(LProfile, 'name');
              if (LName <> '') and not SameText(LName, LRow.RawModel) then
                LRow.Model := LName + ' (' + LRow.RawModel + ')';
              LRow.FileName := JsonText(LProfile, 'file');
              LRow.BaseUrl := JsonText(LProfile, 'base_url');
              LRow.Proxy := JsonText(LProfile, 'proxy');
              LRow.Active := JsonBool(LProfile, 'active');
              LTransport := JsonText(LProfile, 'transport');
              LRow.Transport := LTransport;
              LRow.Route := ProbeTransportName(LTransport);
              LRow.Effort := JsonText(LProfile, 'reasoning_effort');
              LRow.EffortLocked := JsonBool(LProfile, 'reasoning_effort_locked');
              LRow.IdentityOverride := JsonBool(LProfile, 'identity_override');
              LRow.IdentityOverrideDefault := JsonBool(LProfile, 'identity_override_default');
              LRow.IdentityOverrideMode := JsonText(LProfile, 'identity_override_mode');
              LRow.IdentityOverrideSource := JsonText(LProfile, 'identity_override_source');
              if LRow.IdentityOverrideMode = '' then
              begin
                if LRow.IdentityOverride = LRow.IdentityOverrideDefault then
                  LRow.IdentityOverrideMode := 'inherit'
                else if LRow.IdentityOverride then
                  LRow.IdentityOverrideMode := 'force_on'
                else
                  LRow.IdentityOverrideMode := 'force_off';
              end;
              if LRow.IdentityOverrideSource = '' then
              begin
                if SameText(LRow.IdentityOverrideMode, 'inherit') then
                  LRow.IdentityOverrideSource := 'profile'
                else
                  LRow.IdentityOverrideSource := 'runtime_override';
              end;
              LRow.Protocol := JsonText(LProfile, 'protocol');
              if LProfile.Values['reasoning_effort_choices'] is TJSONArray then
              begin
                var LChoices := TJSONArray(LProfile.Values['reasoning_effort_choices']);
                SetLength(LRow.EffortChoices, LChoices.Count);
                for var J := 0 to LChoices.Count - 1 do
                  LRow.EffortChoices[J] := LChoices.Items[J].Value;
              end;
              if LRow.Proxy = '' then
                LRow.Proxy := '(直连)';
              LRows[I] := LRow;
            end;
            LStamp := JsonText(LJson, 'config_stamp');
            if LStamp = '' then
              LStamp := JsonText(LJson, 'settings_stamp');
          finally
            LJson.Free;
          end;
        finally
          LClient.Free;
        end;
      except
        on E: Exception do
          LError := E.Message;
      end;
      QueueToMain(
        procedure
        begin
          FProfilesBusy := False;
          if LGen <> FProfilesGen then
          begin
            if not AQuiet then
              SetBusy(False);
            Exit;
          end;
          UpdateEffortControl;
          if not AQuiet then
            SetBusy(False);
          if LError <> '' then
          begin
            AppendLog('刷新失败：' + LError);
            if not AQuiet then
              MessageDlg(LError, mtError, [mbOK], 0);
          end
          else
          begin
            FillProfileList(LRows);
            FProfilesLoaded := True;
            FSettingsStamp := LStamp;
            if LReloadError <> '' then
            begin
              var LFormatted := FormatReloadError(LReloadError);
              AppendLog('重载配置校验失败（已保持原有有效路由）：' + sLineBreak + LFormatted);
              if not AQuiet then
                MessageDlg('重载配置失败，桥接器已保持原有有效路由：' + sLineBreak + sLineBreak + LFormatted,
                  mtWarning, [mbOK], 0);
            end
            else
              AppendLog(Format('已加载 %d 个模型配置。', [Length(LRows)]));
          end;
        end);
    end).Start;
end;

procedure TMainForm.FillProfileList(const ARows: TArray<TProfileRow>);
var
  I: Integer;
  LItem: TListItem;
  LRow: TProfileRow;
  LPrevious: string;
begin
  if (FProfileList.Selected <> nil) and (FProfileList.Selected.Index < Length(FRows)) then
    LPrevious := FRows[FProfileList.Selected.Index].FileName;
  FProfileList.Items.BeginUpdate;
  try
    FProfileList.Items.Clear;
    FRows := ARows;
    for I := 0 to High(ARows) do
    begin
      LRow := ARows[I];
      LItem := FProfileList.Items.Add;
      if LRow.Active then
      begin
        LItem.Caption := '✓  ' + LRow.Model;
        LItem.Selected := True;
        LItem.Focused := True;
        FActiveFile := LRow.FileName;
      end
      else
        LItem.Caption := LRow.Model;
      LItem.SubItems.Add(LRow.BaseUrl);
      LItem.SubItems.Add(LRow.Proxy);
      LItem.SubItems.Add(LRow.Route);
      LItem.SubItems.Add(LRow.FileName);
    end;
    for I := 0 to High(ARows) do
      if ARows[I].FileName = LPrevious then
      begin
        FProfileList.Items[I].Selected := True;
        FProfileList.Items[I].Focused := True;
        Break;
      end;
  finally
    FProfileList.Items.EndUpdate;
  end;
  AdjustProfileColumns;
  UpdateEffortControl;
end;

procedure TMainForm.ListSelectItem(Sender: TObject; Item: TListItem;
  Selected: Boolean);
begin
  UpdateEffortControl;
  if Selected and (Item.SubItems.Count >= 4) then
    FStatusBar.Panels[2].Text := '选中：' + Item.SubItems[3];
end;

procedure TMainForm.UpdateEffortControl;
var
  LItem: TListItem;
  LRow: TProfileRow;
  LHasRow: Boolean;
  I, J, LIndex: Integer;
  LCaption: string;
  LScopeSuffix: string;
begin
  LIndex := -1;
  LHasRow := False;
  LRow := Default(TProfileRow);
  LItem := FProfileList.Selected;
  if (LItem <> nil) and (LItem.Index >= 0) and (LItem.Index < Length(FRows)) then
  begin
    LRow := FRows[LItem.Index];
    LHasRow := True;
  end;
  if LHasRow then
  begin
    if LRow.Active then
      LScopeSuffix := '（当前活动）'
    else
      LScopeSuffix := '（选中项）';
  end
  else
    LScopeSuffix := '';
  if LRow.Protocol = 'gemini' then
    FEffortLabel.Caption := 'Gemini 推理档位' + LScopeSuffix
  else if LRow.Protocol = 'openai' then
    FEffortLabel.Caption := 'OpenAI 推理档位' + LScopeSuffix
  else if (LRow.Protocol = 'anthropic') and (Length(LRow.EffortChoices) > 0) then
    FEffortLabel.Caption := 'DeepSeek 推理档位' + LScopeSuffix
  else
    FEffortLabel.Caption := '推理档位';
  if FEffortBox.Items.Count <> Length(LRow.EffortChoices) then FEffortBox.Clear;
  for I := 0 to High(LRow.EffortChoices) do
  begin
    LCaption := LRow.EffortChoices[I];
    for J := Low(EFFORT_VALUES) to High(EFFORT_VALUES) do
      if LRow.EffortChoices[I] = EFFORT_VALUES[J] then
      begin
        LCaption := EFFORT_CAPTIONS[J];
        Break;
      end;
    if I >= FEffortBox.Items.Count then FEffortBox.Items.Add(LCaption)
    else if FEffortBox.Items[I] <> LCaption then FEffortBox.Items[I] := LCaption;
    if LRow.EffortChoices[I] = LRow.Effort then LIndex := I;
  end;
  FEffortBox.Enabled := (LIndex >= 0) and not LRow.EffortLocked and (FStatusLabel.Tag = 1) and
    not (FBusy or FProfilesBusy);
  if not FEffortBox.DroppedDown and (FEffortBox.ItemIndex <> LIndex) then
    FEffortBox.ItemIndex := LIndex;

  if Assigned(FIdentityBox) and Assigned(FIdentityLabel) then
  begin
    FUpdatingControls := True;
    try
      if LHasRow then
      begin
        var LEffectiveText: string;
        var LSourceText: string;
        var LInheritCaption: string;
        var LModeIdx: Integer;
        if LRow.IdentityOverride then
          LEffectiveText := '开'
        else
          LEffectiveText := '关';
        if SameText(LRow.IdentityOverrideSource, 'runtime_override') then
          LSourceText := '运行时覆盖'
        else
          LSourceText := '配置文件';
        FIdentityLabel.Caption := Format('身份覆盖（生效：%s·%s）', [LEffectiveText, LSourceText]);
        if LRow.IdentityOverrideDefault then
          LInheritCaption := '继承配置文件（默认开）'
        else
          LInheritCaption := '继承配置文件（默认关）';
        if FIdentityBox.Items.Count <> 3 then
        begin
          FIdentityBox.Clear;
          FIdentityBox.Items.Add(LInheritCaption);
          FIdentityBox.Items.Add('强制开启');
          FIdentityBox.Items.Add('强制关闭');
        end
        else if FIdentityBox.Items[0] <> LInheritCaption then
          FIdentityBox.Items[0] := LInheritCaption;
        if SameText(LRow.IdentityOverrideMode, 'force_on') then
          LModeIdx := 1
        else if SameText(LRow.IdentityOverrideMode, 'force_off') then
          LModeIdx := 2
        else
          LModeIdx := 0;
        if not FIdentityBox.DroppedDown and (FIdentityBox.ItemIndex <> LModeIdx) then
          FIdentityBox.ItemIndex := LModeIdx;
        FIdentityBox.Enabled := (FStatusLabel.Tag = 1) and not (FBusy or FProfilesBusy);
      end
      else
      begin
        FIdentityLabel.Caption := '身份覆盖：-';
        FIdentityBox.ItemIndex := -1;
        FIdentityBox.Enabled := False;
      end;
    finally
      FUpdatingControls := False;
    end;
  end;
  if Assigned(FDeepTestButton) then
    FDeepTestButton.Enabled := LHasRow and SameText(LRow.Protocol, 'openai') and
      (FStatusLabel.Tag = 1) and not (FBusy or FDeepTestInFlight);
  if Assigned(FDiagButton) then
    FDiagButton.Enabled := (FStatusLabel.Tag = 1) and not (FBusy or FDiagInFlight);
  if (FStatusLabel.Tag = 1) and not FBusy then
    FSwitchButton.Enabled := Length(FRows) > 0;
end;

procedure TMainForm.EffortSelected(Sender: TObject);
var
  LItem: TListItem;
  LEffort: string;
begin
  LItem := FProfileList.Selected;
  if (LItem = nil) or (LItem.Index < 0) or (LItem.Index >= Length(FRows)) or
     (FEffortBox.ItemIndex < 0) then Exit;
  if FEffortBox.ItemIndex >= Length(FRows[LItem.Index].EffortChoices) then Exit;
  LEffort := FRows[LItem.Index].EffortChoices[FEffortBox.ItemIndex];
  if LEffort <> FRows[LItem.Index].Effort then
    UpdateProfileAsync(FRows[LItem.Index].FileName, LEffort);
end;

procedure TMainForm.IdentityOverrideSelected(Sender: TObject);
var
  LItem: TListItem;
  LMode: string;
begin
  if FUpdatingControls then
    Exit;
  LItem := FProfileList.Selected;
  if (LItem = nil) or (LItem.Index < 0) or (LItem.Index >= Length(FRows)) then
    Exit;
  case FIdentityBox.ItemIndex of
    0: LMode := 'inherit';
    1: LMode := 'force_on';
    2: LMode := 'force_off';
  else
    Exit;
  end;
  if not SameText(LMode, FRows[LItem.Index].IdentityOverrideMode) then
    UpdateIdentityOverrideAsync(FRows[LItem.Index].FileName, LMode);
end;

procedure TMainForm.UpdateIdentityOverrideAsync(const AFileName, AMode: string);
begin
  if FClosing or FBusy then
    Exit;
  SetBusy(True);
  Inc(FWorkerCount);
  TThread.CreateAnonymousThread(
    procedure
    var
      LClient: THTTPClient;
      LRequest: TJSONObject;
      LResult: TJSONObject;
      LEffectiveText: string;
      LSourceText: string;
      LError: string;
    begin
      LError := '';
      LEffectiveText := '';
      LSourceText := '';
      try
        LClient := NewHttpClient(ACTION_RESPONSE_TIMEOUT_MS);
        try
          LRequest := TJSONObject.Create;
          try
            LRequest.AddPair('file', AFileName);
            LRequest.AddPair('mode', AMode);
            if SameText(AMode, 'force_on') then
              LRequest.AddPair('enabled', TJSONBool.Create(True))
            else if SameText(AMode, 'force_off') then
              LRequest.AddPair('enabled', TJSONBool.Create(False))
            else
              LRequest.AddPair('enabled', TJSONNull.Create);
            LResult := PostJsonWith(
              LClient,
              '/admin/profiles/identity-override',
              LRequest.ToJSON
            );
            try
              if JsonBool(LResult, 'identity_override') then
                LEffectiveText := '开启'
              else
                LEffectiveText := '关闭';
              if SameText(JsonText(LResult, 'identity_override_source'), 'runtime_override') then
                LSourceText := '运行时覆盖'
              else
                LSourceText := '配置文件';
            finally
              LResult.Free;
            end;
          finally
            LRequest.Free;
          end;
        finally
          LClient.Free;
        end;
      except
        on E: Exception do
          LError := E.Message;
      end;
      QueueToMain(
        procedure
        begin
          SetBusy(False);
          if LError <> '' then
          begin
            // 失败时回弹下拉框到真实后端状态，不展示虚假成功。
            UpdateEffortControl;
            AppendLog('更新身份覆盖模式失败：' + LError);
            MessageDlg(LError, mtError, [mbOK], 0);
          end
          else
          begin
            StartProfilesRefresh(True);
            if SameText(AMode, 'inherit') then
              AppendLog(Format('%s 已恢复「继承配置文件」（当前生效：%s，来源：%s），下一次请求生效',
                [AFileName, LEffectiveText, LSourceText]))
            else if SameText(AMode, 'force_on') then
              AppendLog(Format('%s 已设为「强制开启」身份覆盖（当前生效：%s，来源：%s，不改动原配置文件），下一次请求生效',
                [AFileName, LEffectiveText, LSourceText]))
            else
              AppendLog(Format('%s 已设为「强制关闭」身份覆盖（当前生效：%s，来源：%s，不改动原配置文件），下一次请求生效',
                [AFileName, LEffectiveText, LSourceText]));
          end;
        end);
    end).Start;
end;

procedure TMainForm.UpdateProfileAsync(const AFileName, AEffort: string);
begin
  if FClosing or FBusy then
    Exit;
  SetBusy(True);
  Inc(FWorkerCount);
  TThread.CreateAnonymousThread(
    procedure
    var
      LClient: THTTPClient;
      LRequest: TJSONObject;
      LResult: TJSONObject;
      LError: string;
    begin
      LError := '';
      try
        LClient := NewHttpClient(ACTION_RESPONSE_TIMEOUT_MS);
        try
          LRequest := TJSONObject.Create;
          try
            LRequest.AddPair('file', AFileName);
            if AEffort = '' then
              LResult := PostJsonWith(LClient, '/admin/active-profile', LRequest.ToJSON)
            else
            begin
              LRequest.AddPair('effort', AEffort);
              LResult := PostJsonWith(LClient, '/admin/profiles/reasoning-effort', LRequest.ToJSON);
            end;
          finally
            LRequest.Free;
          end;
          LResult.Free;
        finally
          LClient.Free;
        end;
      except
        on E: Exception do
          LError := E.Message;
      end;
      QueueToMain(
        procedure
        begin
          SetBusy(False);
          if LError <> '' then
          begin
            // 失败时把下拉框回弹到真实后端状态，绝不展示虚假成功。
            UpdateEffortControl;
            AppendLog('更新配置失败：' + LError);
            MessageDlg(LError, mtError, [mbOK], 0);
          end
          else if AEffort <> '' then
          begin
            StartProfilesRefresh(True);
            AppendLog(AFileName + ' 推理档位已保存：' + AEffort + '，下一次请求生效');
          end
          else
          begin
            AppendLog('模型已切换：' + AFileName);
            StartProfilesRefresh(True);
          end;
        end);
    end).Start;
end;

procedure TMainForm.RefreshClick(Sender: TObject);
begin
  StartProfilesRefresh(False);
end;

procedure TMainForm.SwitchClick(Sender: TObject);
begin
  if not Assigned(FProfileList.Selected) then
  begin
    MessageDlg('请先选择一个模型配置。', mtInformation, [mbOK], 0);
    Exit;
  end;
  if (FProfileList.Selected.Index < 0) or
     (FProfileList.Selected.Index >= Length(FRows)) then
    Exit;
  UpdateProfileAsync(FRows[FProfileList.Selected.Index].FileName);
end;

procedure TMainForm.TestSelectedClick(Sender: TObject);
begin
  if not Assigned(FProfileList.Selected) then
  begin
    MessageDlg('请先选择一个模型配置。', mtInformation, [mbOK], 0);
    Exit;
  end;
  if (FProfileList.Selected.Index < 0) or
     (FProfileList.Selected.Index >= Length(FRows)) then
    Exit;
  TestProfileAsync(FRows[FProfileList.Selected.Index].FileName);
end;

procedure TMainForm.DeepTestClick(Sender: TObject);
var
  LRow: TProfileRow;
  LBaseEffort: string;
  LSelectedEffort: string;
  LCallEstimate: string;
  LDurationHint: string;
  LHasLow: Boolean;
  C: string;
begin
  if FDeepTestInFlight then
  begin
    MessageDlg('已有深度兼容测试正在运行，请等待当前测试完成。', mtInformation, [mbOK], 0);
    Exit;
  end;
  if not Assigned(FProfileList.Selected) then
  begin
    MessageDlg('请先选择一个 OpenAI 模型配置。', mtInformation, [mbOK], 0);
    Exit;
  end;
  if (FProfileList.Selected.Index < 0) or
     (FProfileList.Selected.Index >= Length(FRows)) then
    Exit;
  LRow := FRows[FProfileList.Selected.Index];
  if not SameText(LRow.Protocol, 'openai') then
  begin
    MessageDlg('深度兼容测试仅适用于 OpenAI 配置。', mtInformation, [mbOK], 0);
    Exit;
  end;
  LHasLow := False;
  for C in LRow.EffortChoices do
    if SameText(C, 'low') then
    begin
      LHasLow := True;
      Break;
    end;
  if LHasLow then
    LBaseEffort := EffortCaption('low')
  else
    LBaseEffort := EffortCaption('default');
  if LRow.Effort <> '' then
    LSelectedEffort := EffortCaption(LRow.Effort)
  else
    LSelectedEffort := EffortCaption('default');
  if SameText(LRow.Transport, 'openai-responses') then
    LCallEstimate := '约 7 次上游请求（JSON、SSE、原生 Token 计数、Structured Outputs、工具调用与续接、当前档位校验）'
  else
    LCallEstimate := '约 6 次上游请求（JSON、SSE、Structured Outputs、工具调用与续接、当前档位校验；Chat 无原生计数端点）';
  if SameText(LRow.Effort, 'xhigh') or SameText(LRow.Effort, 'max') then
    LDurationHint := '约 20 秒 – 4 分钟（受所选高推理档位和上游排队影响，服务端超时上限 240 秒）'
  else
    LDurationHint := '约 10 秒 – 2.5 分钟（受上游响应速度影响，服务端超时上限 150 秒）';
  if MessageDlg(
    '即将执行 OpenAI 深度兼容测试（不会修改活动配置，也不会污染生产续接缓存）：' + sLineBreak + sLineBreak +
    '• 实际模型：' + LRow.RawModel + '（' + LRow.Route + '）' + sLineBreak +
    '• 当前选定推理档位：' + LSelectedEffort + sLineBreak +
    '• 基础检查使用档位：' + LBaseEffort + '（最后一项单独验证当前选定档位）' + sLineBreak +
    '• 预计调用次数：' + LCallEstimate + sLineBreak +
    '• 预计耗时范围：' + LDurationHint + sLineBreak +
    '• 费用提示：本次探测将向所选上游发送真实合成无敏感请求，可能产生 API 费用（具体计费以供应商账单为准）。' + sLineBreak + sLineBreak +
    '是否继续？',
    mtConfirmation,
    [mbYes, mbNo],
    0
  ) <> mrYes then
    Exit;
  DeepTestProfileAsync(LRow.FileName);
end;

procedure TMainForm.DiagClick(Sender: TObject);
begin
  FetchDiagnosticsAsync;
end;

// 探测失败阶段：探针 API 返回的稳定阶段标识 → 简洁中文标签。
function TMainForm.ProbeStageName(const AStage: string): string;
begin
  if AStage = 'resolve' then Result := '配置解析'
  else if AStage = 'auth' then Result := '鉴权'
  else if AStage = 'request' then Result := '请求'
  else if AStage = 'upstream' then Result := '上游'
  else if AStage = 'response' then Result := '响应'
  else if AStage = 'timeout' then Result := '超时'
  else if AStage = 'protocol' then Result := '协议'
  else if AStage = 'bridge' then Result := '桥接器'
  else Result := AStage;
end;

// 探测传输协议标识 → 保留协议名称（中英混排仍易于辨认，不强行音译）。
function TMainForm.ProbeTransportName(const ATransport: string): string;
begin
  if ATransport = 'anthropic' then Result := 'Anthropic'
  else if ATransport = 'gemini-interactions' then Result := 'Gemini Interactions'
  else if ATransport = 'openai-chat' then Result := 'OpenAI Chat'
  else if ATransport = 'openai-responses' then Result := 'OpenAI Responses'
  else if ATransport = 'openai' then Result := 'OpenAI'
  else if ATransport = 'gemini' then Result := 'Gemini'
  else Result := ATransport;
end;

// 翻译桥接器稳定拥有的探测报错文案；上游/提供程序原文一律原样保留，
// 避免对英文免费文本做机器式替换或误改技术详情。
function TMainForm.LocalizeProbeMessage(const AMessage: string): string;
const
  CUnknownProfilePrefix = 'Unknown provider profile ''';
  CTimeoutPrefix = 'Profile probe timed out after ';
  CCannotReadPrefix = 'Cannot read probe response: ';
begin
  Result := AMessage;
  if Result = '' then
    Exit;
  if SameText(Result, 'Cannot read provider routing state') then
    Exit('无法读取提供程序路由状态');
  if SameText(Result,
    'Profile probe received an invalid Anthropic message response') then
    Exit('探测响应不是有效的 Anthropic message');
  if SameText(Result,
    'LocalGemini requires GEMINI_API_KEY or GEMINI_BRIDGE_API_KEY_PROFILE') then
    Exit('本地 Gemini 需要 GEMINI_API_KEY 或 GEMINI_BRIDGE_API_KEY_PROFILE');
  if SameText(Result, 'Profile probe failed without a structured error message') then
    Exit('探测失败：未收到结构化错误信息');
  // 以下三条带动态片段（文件名 / 毫秒数 / 底层错误），逐段译出并保留细节。
  if Copy(Result, 1, Length(CUnknownProfilePrefix)) = CUnknownProfilePrefix then
    Exit('未找到模型配置：' +
      Copy(Result, Length(CUnknownProfilePrefix) + 1,
        Length(Result) - Length(CUnknownProfilePrefix) - 1));
  if Copy(Result, 1, Length(CTimeoutPrefix)) = CTimeoutPrefix then
    Exit('探测超时（上限 ' +
      Copy(Result, Length(CTimeoutPrefix) + 1,
        Length(Result) - Length(CTimeoutPrefix) - 3) + ' ms）');
  if Copy(Result, 1, Length(CCannotReadPrefix)) = CCannotReadPrefix then
    Exit('无法读取探测响应：' +
      Copy(Result, Length(CCannotReadPrefix) + 1, MaxInt));
end;

// 成功文案按探针返回的 transport / upstream_status 渲染为自然中文，
// 不再直接显示后端的英文通用成功消息。
function TMainForm.ProbeSuccessSummary(const ATransport, AUpstreamStatus,
  ARawMessage: string): string;
begin
  Result := ProbeTransportName(ATransport);
  if Result <> '' then
  begin
    Result := Result + ' 上游响应有效';
    if AUpstreamStatus <> '' then
      Result := Result + '（HTTP ' + AUpstreamStatus + '）';
    Exit;
  end;
  // 旧版桥接器未返回 transport：退回后端成功文案，避免丢失信息。
  if ARawMessage <> '' then
    Result := ARawMessage
  else
    Result := '上游响应有效';
end;

// 探测网络分阶段耗时。响应头阶段包含 DNS、建连、代理隧道、TLS、
// 重试和上游排队；连接复用时不把它误报为单独的“连接耗时”。
function TMainForm.ProbeNetworkSummary(const AProxyMode, AProxyUrl,
  AResponseHeadersMs, AFirstByteMs, AResponseBodyMs,
  ATotalMs: string): string;
  procedure AddPart(const ALabel, AValue: string);
  begin
    if AValue = '' then
      Exit;
    if Result <> '' then
      Result := Result + '；';
    Result := Result + ALabel + '：' + AValue;
  end;
begin
  Result := '';
  if SameText(AProxyMode, 'proxy') then
  begin
    if AProxyUrl <> '' then
      AddPart('代理', AProxyUrl)
    else
      AddPart('代理模式', '代理');
  end
  else if SameText(AProxyMode, 'direct') then
    AddPart('代理模式', '直连');
  if AResponseHeadersMs <> '' then
    AddPart('连接/响应头', AResponseHeadersMs + ' ms');
  if AFirstByteMs <> '' then
    AddPart('首包', AFirstByteMs + ' ms');
  if AResponseBodyMs <> '' then
    AddPart('响应体完成', AResponseBodyMs + ' ms');
  if ATotalMs <> '' then
    AddPart('总耗时', ATotalMs + ' ms');
end;

procedure TMainForm.TestProfileAsync(const AFileName: string);
begin
  // 探测使用独立在途状态：只禁用“测试”按钮并拒绝重复探测，
  // 不进入全局 FBusy，窗口与其余操作保持可用。
  if FClosing or FBusy or FTestInFlight then
    Exit;
  FTestInFlight := True;
  FTestButton.Enabled := False;
  FTestResultLabel.Caption := '测试中：' + AFileName;
  FTestResultLabel.Font.Color := $00606060;
  Inc(FWorkerCount);
  TThread.CreateAnonymousThread(
    procedure
    var
      LClient: THTTPClient;
      LRequest: TJSONObject;
      LHeaders: TNetHeaders;
      LStream: TStringStream;
      LResponse: IHTTPResponse;
      LValue: TJSONValue;
      LJson: TJSONObject;
      LNetwork: TJSONObject;
      LResponseText: string;
      LStatus: string;
      LLatencyMs: string;
      LTransport: string;
      LUpstreamStatus: string;
      LConfiguredModel: string;
      LResponseModel: string;
      LModelMatch: string;
      LMessage: string;
      LStage: string;
      LProxyMode: string;
      LProxyUrl: string;
      LResponseHeadersMs: string;
      LFirstByteMs: string;
      LResponseBodyMs: string;
      LTotalMs: string;
      LError: string;
    begin
      LError := '';
      LStatus := '';
      LLatencyMs := '';
      LConfiguredModel := '';
      LResponseModel := '';
      LModelMatch := '';
      LMessage := '';
      LStage := '';
      LProxyMode := '';
      LProxyUrl := '';
      LResponseHeadersMs := '';
      LFirstByteMs := '';
      LResponseBodyMs := '';
      LTotalMs := '';
      try
        LClient := NewHttpClient(PROBE_RESPONSE_TIMEOUT_MS);
        try
          SetLength(LHeaders, 2);
          LHeaders[0].Name := 'Content-Type';
          LHeaders[0].Value := 'application/json';
          LHeaders[1].Name := 'Authorization';
          LHeaders[1].Value := 'Bearer ' + FLocalAuthToken;
          LRequest := TJSONObject.Create;
          try
            LRequest.AddPair('file', AFileName);
            LStream := TStringStream.Create(LRequest.ToJSON, TEncoding.UTF8);
          finally
            LRequest.Free;
          end;
          try
            LResponse := LClient.Post(
              FBridgeUrl + '/admin/profiles/test',
              LStream,
              nil,
              LHeaders
            );
            LResponseText := LResponse.ContentAsString(TEncoding.UTF8);
            LValue := TJSONObject.ParseJSONValue(LResponseText);
            if not (LValue is TJSONObject) then
            begin
              LValue.Free;
              raise Exception.CreateFmt('HTTP %d: %s', [
                LResponse.StatusCode,
                LResponseText
              ]);
            end;
            LJson := TJSONObject(LValue);
            try
              LStatus := JsonText(LJson, 'status');
              LLatencyMs := JsonText(LJson, 'latency_ms');
              LTransport := JsonText(LJson, 'transport');
              LUpstreamStatus := JsonText(LJson, 'upstream_status');
              LConfiguredModel := JsonText(LJson, 'model');
              LResponseModel := JsonText(LJson, 'response_model');
              LModelMatch := JsonText(LJson, 'model_match');
              if LJson.Values['network'] is TJSONObject then
              begin
                LNetwork := TJSONObject(LJson.Values['network']);
                LProxyMode := JsonText(LNetwork, 'proxy_mode');
                LProxyUrl := JsonText(LNetwork, 'proxy_url');
                LResponseHeadersMs := JsonText(LNetwork, 'response_headers_ms');
                LFirstByteMs := JsonText(LNetwork, 'first_byte_ms');
                LResponseBodyMs := JsonText(LNetwork, 'response_body_ms');
                LTotalMs := JsonText(LNetwork, 'total_ms');
              end;
              if LJson.Values['error'] is TJSONObject then
              begin
                LStage := JsonText(TJSONObject(LJson.Values['error']), 'stage');
                LMessage := JsonText(TJSONObject(LJson.Values['error']), 'message');
              end
              else
              begin
                LMessage := JsonText(LJson, 'message');
                if LMessage = '' then
                  LMessage := JsonText(LJson, 'error');
              end;
              if (LStatus = '') and
                 ((LResponse.StatusCode < 200) or
                  (LResponse.StatusCode >= 300)) then
                LStatus := 'error';
              if not SameText(LStatus, 'ok') then
              begin
                if LStage = '' then
                  LStage := 'bridge';
                if LMessage = '' then
                  LMessage := Format(
                    '桥接器返回 HTTP %d',
                    [LResponse.StatusCode]
                  );
              end;
            finally
              LJson.Free;
            end;
          finally
            LStream.Free;
          end;
        finally
          LClient.Free;
        end;
      except
        on E: Exception do
          LError := E.Message;
      end;
      QueueToMain(
        procedure
        var
          LDisplay: string;
          LSummary: string;
          LNetworkSummary: string;
          LStageZh: string;
          LMessageZh: string;
        begin
          // AFileName 是发起探测时捕获的原始文件：探测期间可更改选中项，
          // 结果与日志仍归属原模型；若其他操作仍在忙（FBusy）则不恢复按钮。
          FTestInFlight := False;
          FTestButton.Enabled :=
            (FStatusLabel.Tag = 1) and not FBusy;
          LNetworkSummary := ProbeNetworkSummary(
            LProxyMode, LProxyUrl, LResponseHeadersMs,
            LFirstByteMs, LResponseBodyMs, LTotalMs
          );
          if LError <> '' then
          begin
            FTestResultLabel.Caption := '测试失败：' + LError;
            FTestResultLabel.Font.Color := $00800000;
            AppendLog('模型连通性测试失败：' + AFileName + ' -- ' + LError);
          end
          else if SameText(LStatus, 'ok') then
          begin
            FTestResultLabel.Caption := '测试通过：' + LLatencyMs + ' ms';
            FTestResultLabel.Font.Color := $00106410;
            LSummary := ProbeSuccessSummary(LTransport, LUpstreamStatus, LMessage);
            if LModelMatch <> '' then
              LSummary := LSummary + '；' +
                ModelMatchCaption(LModelMatch, LConfiguredModel, LResponseModel);
            if LNetworkSummary <> '' then
              LSummary := LSummary + '；' + LNetworkSummary;
            AppendLog(
              Format('模型连通性测试通过：%s（%s）', [
                AFileName, LSummary
              ])
            );
          end
          else
          begin
            LStageZh := ProbeStageName(LStage);
            LMessageZh := LocalizeProbeMessage(LMessage);
            LDisplay := '测试失败：' + LStageZh + '：' + LMessageZh;
            if Length(LDisplay) > 24 then
              LDisplay := Copy(LDisplay, 1, 24) + '…';
            FTestResultLabel.Caption := LDisplay;
            FTestResultLabel.Font.Color := $00800000;
            if LNetworkSummary <> '' then
              AppendLog(
                Format('模型连通性测试失败：%s -- %s：%s（%s）', [
                  AFileName, LStageZh, LMessageZh, LNetworkSummary
                ])
              )
            else
              AppendLog(
                Format('模型连通性测试失败：%s -- %s：%s', [
                  AFileName, LStageZh, LMessageZh
                ])
              );
          end;
        end);
    end).Start;
end;

procedure TMainForm.DeepTestProfileAsync(const AFileName: string);
begin
  if FClosing or FBusy or FDeepTestInFlight then
    Exit;
  FDeepTestInFlight := True;
  if Assigned(FDeepTestButton) then
    FDeepTestButton.Enabled := False;
  AppendLog('开始深度兼容测试：' + AFileName + '（隔离缓存，不改变当前活动模型）...');
  Inc(FWorkerCount);
  TThread.CreateAnonymousThread(
    procedure
    var
      LClient: THTTPClient;
      LRequest: TJSONObject;
      LJson: TJSONObject;
      LChecks: TJSONArray;
      LItem: TJSONObject;
      LDetailObj: TJSONObject;
      LSummaryObj: TJSONObject;
      LStatus: string;
      LConfiguredModel, LReportedModel, LModelMatch: string;
      LBaseEffort, LSelEffort: string;
      LPassed, LDegraded, LFailed, LTimeout, LSkipped, LUnverified: string;
      LCheckStatus, LNote: string;
      LLines: TArray<string>;
      LError: string;
      I: Integer;
    begin
      LError := '';
      LStatus := '';
      LConfiguredModel := '';
      LReportedModel := '';
      LModelMatch := '';
      LBaseEffort := '';
      LSelEffort := '';
      LPassed := '0';
      LDegraded := '0';
      LFailed := '0';
      LTimeout := '0';
      LSkipped := '0';
      LUnverified := '0';
      try
        LClient := NewHttpClient(DEEP_PROBE_RESPONSE_TIMEOUT_MS);
        try
          LRequest := TJSONObject.Create;
          try
            LRequest.AddPair('file', AFileName);
            LRequest.AddPair('confirm_billable', TJSONBool.Create(True));
            LJson := PostJsonWith(LClient, '/admin/profiles/deep-test', LRequest.ToJSON);
          finally
            LRequest.Free;
          end;
          try
            LStatus := JsonText(LJson, 'status');
            LConfiguredModel := JsonText(LJson, 'configured_model');
            if LConfiguredModel = '' then
              LConfiguredModel := JsonText(LJson, 'model');
            LReportedModel := JsonText(LJson, 'upstream_reported_model');
            LModelMatch := JsonText(LJson, 'model_match');
            LBaseEffort := JsonText(LJson, 'base_probe_effort');
            LSelEffort := JsonText(LJson, 'effective_reasoning_effort');
            if LJson.Values['summary'] is TJSONObject then
            begin
              LSummaryObj := TJSONObject(LJson.Values['summary']);
              LPassed := JsonText(LSummaryObj, 'passed');
              LDegraded := JsonText(LSummaryObj, 'degraded');
              LFailed := JsonText(LSummaryObj, 'failed');
              LTimeout := JsonText(LSummaryObj, 'timeout');
              LSkipped := JsonText(LSummaryObj, 'skipped');
              LUnverified := JsonText(LSummaryObj, 'unverified');
              if LDegraded = '' then LDegraded := '0';
              if LTimeout = '' then LTimeout := '0';
              if LUnverified = '' then LUnverified := '0';
            end;
            if LJson.Values['checks'] is TJSONArray then
            begin
              LChecks := TJSONArray(LJson.Values['checks']);
              SetLength(LLines, LChecks.Count);
              for I := 0 to LChecks.Count - 1 do
              begin
                LItem := LChecks.Items[I] as TJSONObject;
                LCheckStatus := JsonText(LItem, 'status');
                LNote := '';
                if LItem.Values['detail'] is TJSONObject then
                begin
                  LDetailObj := TJSONObject(LItem.Values['detail']);
                  var LChkMatch := JsonText(LDetailObj, 'model_match');
                  var LChkModel := JsonText(LDetailObj, 'upstream_reported_model');
                  if LChkModel = '' then
                    LChkModel := JsonText(LDetailObj, 'response_model');
                  if JsonText(LDetailObj, 'failure_reason') <> '' then
                    LNote := ' 原因=' + JsonText(LDetailObj, 'failure_reason')
                  else if JsonText(LDetailObj, 'fallback_reason') <> '' then
                    LNote := ' 降级原因=' + JsonText(LDetailObj, 'fallback_reason')
                  else if JsonText(LDetailObj, 'reason') <> '' then
                    LNote := ' 说明=' + JsonText(LDetailObj, 'reason')
                  else if JsonText(LDetailObj, 'source') <> '' then
                    LNote := ' 来源=' + JsonText(LDetailObj, 'source')
                  else if JsonText(LDetailObj, 'replayed_reasoning_items') <> '' then
                    LNote := ' 回放reasoning=' + JsonText(LDetailObj, 'replayed_reasoning_items');
                  if SameText(LChkMatch, 'unreported') then
                    LNote := LNote + ' [上游未报告模型]'
                  else if SameText(LChkMatch, 'unexpected_substitution') then
                    LNote := LNote + ' [模型不匹配=' + LChkModel + ']'
                  else if SameText(LChkMatch, 'snapshot_or_alias') and (LChkModel <> '') then
                    LNote := LNote + ' [快照=' + LChkModel + ']';
                end;
                LLines[I] := Format('  [%s/%s] %s (%s ms)%s', [
                  DeepCheckStatusCaption(LCheckStatus),
                  LCheckStatus,
                  JsonText(LItem, 'check'),
                  JsonText(LItem, 'latency_ms'),
                  LNote
                ]);
              end;
            end;
          finally
            LJson.Free;
          end;
        finally
          LClient.Free;
        end;
      except
        on E: Exception do
          LError := E.Message;
      end;
      QueueToMain(
        procedure
        var
          LDetailLine: string;
          LModelSummary: string;
        begin
          FDeepTestInFlight := False;
          UpdateEffortControl;
          if LError <> '' then
          begin
            if Pos('HTTP 409', LError) > 0 then
              AppendLog('深度兼容测试已跳过：' + AFileName + ' 已有正在运行的深度兼容测试，请等待完成。')
            else
              AppendLog('深度兼容测试失败：' + AFileName + ' -- ' + LError);
          end
          else
          begin
            if LModelMatch <> '' then
              LModelSummary := '，' +
                ModelMatchCaption(LModelMatch, LConfiguredModel, LReportedModel)
            else
              LModelSummary := '';
            AppendLog(Format(
              '深度兼容测试完成：%s（总状态=%s[%s]%s，基础档位=%s，验证档位=%s，通过=%s，降级=%s，失败=%s，超时=%s，跳过=%s，未验证=%s）',
              [AFileName, DeepCheckStatusCaption(LStatus), LStatus, LModelSummary,
               LBaseEffort, LSelEffort,
               LPassed, LDegraded, LFailed, LTimeout, LSkipped, LUnverified]
            ));
            for LDetailLine in LLines do
              AppendLog(LDetailLine);
          end;
        end);
    end).Start;
end;

procedure TMainForm.FetchDiagnosticsAsync;
begin
  if FClosing or FBusy or FDiagInFlight then
    Exit;
  FDiagInFlight := True;
  if Assigned(FDiagButton) then
    FDiagButton.Enabled := False;
  Inc(FWorkerCount);
  TThread.CreateAnonymousThread(
    procedure
    var
      LClient: THTTPClient;
      LJson: TJSONObject;
      LSummary: TJSONObject;
      LRecent: TJSONArray;
      LLast: TJSONObject;
      LUsage: TJSONObject;
      LTiming: TJSONObject;
      LCont: TJSONObject;
      LLine1: string;
      LLine2: string;
      LError: string;
    begin
      LError := '';
      LLine1 := '';
      LLine2 := '';
      try
        LClient := NewHttpClient(STATUS_RESPONSE_TIMEOUT_MS);
        try
          LJson := GetJsonWith(LClient, '/admin/openai/diagnostics');
          try
            if LJson.Values['summary'] is TJSONObject then
            begin
              LSummary := TJSONObject(LJson.Values['summary']);
              LLine1 := Format(
                'OpenAI 诊断汇总：Messages=%s，CountTokens=%s，续接命中=%s/%s（仅计可续接多轮）',
                [
                  JsonText(LSummary, 'total_messages_requests'),
                  JsonText(LSummary, 'total_count_tokens_requests'),
                  JsonText(LSummary, 'continuation_replayed'),
                  JsonText(LSummary, 'continuation_eligible_lookups')
                ]
              );
            end;
            if (LJson.Values['recent'] is TJSONArray) and
               (TJSONArray(LJson.Values['recent']).Count > 0) then
            begin
              LRecent := TJSONArray(LJson.Values['recent']);
              LLast := LRecent.Items[0] as TJSONObject;
              LUsage := LLast.Values['usage'] as TJSONObject;
              LTiming := LLast.Values['timing_ms'] as TJSONObject;
              LCont := LLast.Values['continuation'] as TJSONObject;
              var LBudgetText := '';
              if LLast.Values['budget'] is TJSONObject then
              begin
                var LBudgetObj := TJSONObject(LLast.Values['budget']);
                if JsonText(LBudgetObj, 'requested_max_tokens') <> '' then
                  LBudgetText := Format(' 预算=%s->%s', [
                    JsonText(LBudgetObj, 'requested_max_tokens'),
                    JsonText(LBudgetObj, 'effective_max_output_tokens')
                  ]);
              end;
              var LSysInfo := '';
              if (JsonText(LCont, 'system_update_count') <> '') and
                 (JsonText(LCont, 'system_update_count') <> '0') then
                LSysInfo := Format(' sys更新=%s次/%sB', [
                  JsonText(LCont, 'system_update_count'),
                  JsonText(LCont, 'system_update_bytes')
                ]);
              if JsonBool(LCont, 'long_context_warning') then
                LSysInfo := LSysInfo + ' [长上下文预警]';
              LLine2 := Format(
                '最近请求：模型=%s 档位=%s 策略=%s(回放=%s/返回=%s)%s%s input=%s output=%s(含reasoning=%s) cached=%s 耗时=%sms',
                [
                  JsonText(LLast, 'configured_model'),
                  JsonText(LLast, 'effective_effort'),
                  JsonText(LCont, 'status'),
                  JsonText(LCont, 'replayed_reasoning_items'),
                  JsonText(LCont, 'returned_reasoning_items'),
                  LBudgetText,
                  LSysInfo,
                  JsonText(LUsage, 'input_tokens'),
                  JsonText(LUsage, 'output_tokens'),
                  JsonText(LUsage, 'reasoning_tokens'),
                  JsonText(LUsage, 'cached_tokens'),
                  JsonText(LTiming, 'total')
                ]
              );
            end;
          finally
            LJson.Free;
          end;
        finally
          LClient.Free;
        end;
      except
        on E: Exception do
          LError := E.Message;
      end;
      QueueToMain(
        procedure
        begin
          FDiagInFlight := False;
          UpdateEffortControl;
          if LError <> '' then
            AppendLog('读取 OpenAI 诊断失败：' + LError)
          else
          begin
            if LLine1 <> '' then
              AppendLog(LLine1);
            if LLine2 <> '' then
              AppendLog(LLine2)
            else
              AppendLog('暂无 OpenAI 请求记录。');
          end;
        end);
    end).Start;
end;

procedure TMainForm.ProfileDblClick(Sender: TObject);
var
  LPos: TPoint;
  LItem: TListItem;
begin
  LPos := FProfileList.ScreenToClient(Mouse.CursorPos);
  LItem := FProfileList.GetItemAt(LPos.X, LPos.Y);
  if (LItem <> nil) and (LItem.Index >= 0) and
     (LItem.Index < Length(FRows)) then
    UpdateProfileAsync(FRows[LItem.Index].FileName);
end;

function TMainForm.FindBridgeRoot: string;
var
  I: Integer;
begin
  Result := ExcludeTrailingPathDelimiter(ExtractFilePath(ParamStr(0)));
  for I := 0 to 5 do
  begin
    if FileExists(Result + '\scripts\start-bridge.ps1') then
      Exit;
    Result := ExtractFileDir(Result);
  end;
  Result := ExcludeTrailingPathDelimiter(ExtractFilePath(ParamStr(0)));
end;

function TMainForm.RunPowerShellScript(const AScriptPath: string): Cardinal;
var
  LCommandLine: string;
  LPowerShell: string;
  LStartupInfo: TStartupInfo;
  LProcessInfo: TProcessInformation;
  LWaitResult: DWORD;
begin
  LPowerShell :=
    GetEnvironmentVariable('SystemRoot') +
    '\System32\WindowsPowerShell\v1.0\powershell.exe';
  LCommandLine := Format(
    '"%s" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%s"',
    [LPowerShell, AScriptPath]
  );
  UniqueString(LCommandLine);
  ZeroMemory(@LStartupInfo, SizeOf(LStartupInfo));
  ZeroMemory(@LProcessInfo, SizeOf(LProcessInfo));
  LStartupInfo.cb := SizeOf(LStartupInfo);
  LStartupInfo.dwFlags := STARTF_USESHOWWINDOW;
  LStartupInfo.wShowWindow := SW_HIDE;

  if not CreateProcess(
    nil,
    PChar(LCommandLine),
    nil,
    nil,
    False,
    CREATE_NO_WINDOW,
    nil,
    PChar(FBridgeRoot),
    LStartupInfo,
    LProcessInfo
  ) then
    RaiseLastOSError;
  try
    LWaitResult := WaitForSingleObject(
      LProcessInfo.hProcess,
      SCRIPT_PROCESS_TIMEOUT_MS
    );
    if LWaitResult = WAIT_FAILED then
      RaiseLastOSError;
    if LWaitResult = WAIT_TIMEOUT then
      raise Exception.Create('服务脚本运行超过 5 分钟，仍未结束。');
    if LWaitResult <> WAIT_OBJECT_0 then
      raise Exception.CreateFmt('等待服务脚本失败，状态码 %d。', [LWaitResult]);
    if not GetExitCodeProcess(LProcessInfo.hProcess, Result) then
      RaiseLastOSError;
  finally
    CloseHandle(LProcessInfo.hThread);
    CloseHandle(LProcessInfo.hProcess);
  end;
end;

procedure TMainForm.StartStopAsync(const AStart: Boolean);
begin
  if FClosing then
    Exit;
  SetBusy(True);
  Inc(FWorkerCount);
  TThread.CreateAnonymousThread(
    procedure
    var
      LExitCode: Cardinal;
      LError: string;
      LScript: string;
      LLogOk: string;
      LLogFail: string;
    begin
      LError := '';
      if AStart then
      begin
        LScript := FBridgeRoot + '\scripts\start-bridge.ps1';
        LLogOk := '桥接器已启动。';
        LLogFail := '启动失败：';
      end
      else
      begin
        LScript := FBridgeRoot + '\scripts\stop-bridge.ps1';
        LLogOk := '桥接器已停止。';
        LLogFail := '停止失败：';
      end;
      try
        LExitCode := RunPowerShellScript(LScript);
        if LExitCode <> 0 then
          raise Exception.CreateFmt('脚本返回错误码 %d', [LExitCode]);
        if AStart then
          Sleep(500);
      except
        on E: Exception do
          LError := E.Message;
      end;
      QueueToMain(
        procedure
        begin
          SetBusy(False);
          if LError <> '' then
          begin
            AppendLog(LLogFail + LError);
            MessageDlg(LError, mtError, [mbOK], 0);
          end
          else
            AppendLog(LLogOk);
        end);
    end).Start;
end;

procedure TMainForm.StartClick(Sender: TObject);
begin
  StartStopAsync(True);
end;

procedure TMainForm.StopClick(Sender: TObject);
begin
  StartStopAsync(False);
end;

procedure TMainForm.PollTimer(Sender: TObject);
begin
  RefreshStatusAsync(True);
end;

end.
