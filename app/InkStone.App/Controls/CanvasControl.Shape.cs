using System;
using System.Collections.Generic;
using System.Threading.Tasks;
using InkStone.App.Controls.Input;
using InkStone.App.Models;
using InkStone.App.Native;
using InkStone.App.Shortcuts;
using Microsoft.UI.Xaml.Controls;
using Windows.Foundation;
using Windows.System;

namespace InkStone.App.Controls;

public sealed partial class CanvasControl
{
    private enum ShapeEditHandle
    {
        None,
        Move,
        Scale0, Scale1, Scale2, Scale3, Scale4, Scale5, Scale6, Scale7,
        Rotate,
        Corner,
        LineStart,
        LineEnd,
    }

    private sealed class ShapeDraftState
    {
        public float X;
        public float Y;
        public float Width;
        public float Height;
        public float Rotation;

        public ShapeDraftState Clone() => new()
        {
            X = X, Y = Y, Width = Width, Height = Height, Rotation = Rotation
        };
    }

    private ShapeDraftState? _shapeDraft;
    private ShapeDraftState? _shapeEditBackup;
    private ShapeEditHandle _shapeEditHandle = ShapeEditHandle.None;
    private Point _shapeCreateAnchorDoc;
    private Point _shapeLastDragDoc;
    private Point _shapeEditPressDoc;
    private float _shapeEditStartRadius;
    private double _shapeEditStartAngle;
    private bool _shapeCreateDragged;
    private bool _shapeDialogOpen;
    private InkMaskOp _shapeSelectionOp;

    internal bool HasActiveShapeDraft => _shapeDraft != null;

    private void HookShapeEvents(StudioViewModel viewModel)
    {
        viewModel.ShapeOptionsChanged += OnShapeOptionsChanged;
        viewModel.RequestCommitShapeDraft += CommitShapeDraft;
        viewModel.RequestCancelShapeDraft += CancelShapeDraft;
    }

    private void UnhookShapeEvents(StudioViewModel viewModel)
    {
        viewModel.ShapeOptionsChanged -= OnShapeOptionsChanged;
        viewModel.RequestCommitShapeDraft -= CommitShapeDraft;
        viewModel.RequestCancelShapeDraft -= CancelShapeDraft;
    }

    private void OnShapeOptionsChanged()
    {
        if (_viewModel == null || _shapeDraft == null) return;
        PushShapePreviewToEngine();
        RefreshShapeOverlay();
    }

    private void BeginShapePointerPressed(
        CanvasPointerEvent e,
        CanvasPoint pt,
        Point doc,
        Point view,
        WinModifiers effectiveMods)
    {
        if (_viewModel == null || _shapeDialogOpen) return;
        _shapeSelectionOp = CurrentMaskOp(e.Modifiers);

        // If a live shape draft is already active, hit-test its handles / interior first.
        if (_shapeDraft != null)
        {
            var handle = HitTestShapeHandle(view, doc);
            if (handle != ShapeEditHandle.None)
            {
                _shapeEditHandle = handle;
                _shapeEditBackup = _shapeDraft.Clone();
                _shapeEditPressDoc = doc;
                _shapeEditStartRadius = _viewModel.ShapeCornerRadius;
                double cx = _shapeDraft.X + _shapeDraft.Width * 0.5;
                double cy = _shapeDraft.Y + _shapeDraft.Height * 0.5;
                _shapeEditStartAngle = Math.Atan2(doc.Y - cy, doc.X - cx);
                _gesture = GestureState.ShapeEdit;
                _activePointerId = pt.PointerId;
                e.Capture();
                e.MarkHandled();
                return;
            }

            // Clicking outside commits the current shape and seamlessly starts drawing the next.
            CommitShapeDraft();
        }

        _shapeCreateAnchorDoc = doc;
        _shapeLastDragDoc = doc;
        _shapeCreateDragged = false;
        _shapeDraft = new ShapeDraftState
        {
            X = (float)doc.X,
            Y = (float)doc.Y,
            Width = 0f,
            Height = 0f,
            Rotation = 0f,
        };
        _gesture = GestureState.ShapeCreate;
        _activePointerId = pt.PointerId;
        e.Capture();
        e.MarkHandled();
    }

    private void UpdateShapeCreateGesture(Point view, Point doc, bool shift, bool alt)
    {
        if (_viewModel == null || _shapeDraft == null) return;

        // Photoshop signature gesture: holding Space while dragging moves the entire shape!
        if (_spaceHeld)
        {
            double dx = doc.X - _shapeLastDragDoc.X;
            double dy = doc.Y - _shapeLastDragDoc.Y;
            _shapeCreateAnchorDoc = new Point(_shapeCreateAnchorDoc.X + dx, _shapeCreateAnchorDoc.Y + dy);
        }
        _shapeLastDragDoc = doc;

        if (!_shapeCreateDragged && double.Hypot(view.X - _pressView.X, view.Y - _pressView.Y) >= 3.0)
        {
            _shapeCreateDragged = true;
            _viewModel.SetHasActiveShapeDraft(true);
        }

        if (!_shapeCreateDragged) return;

        if (_viewModel.ActiveShapeKind == InkShapeKind.Line)
        {
            double x0 = _shapeCreateAnchorDoc.X;
            double y0 = _shapeCreateAnchorDoc.Y;
            double dx = doc.X - x0;
            double dy = doc.Y - y0;
            if (shift)
            {
                double len = Math.Sqrt(dx * dx + dy * dy);
                double ang = Math.Round(Math.Atan2(dy, dx) / (Math.PI / 4.0)) * (Math.PI / 4.0);
                dx = len * Math.Cos(ang);
                dy = len * Math.Sin(ang);
            }
            if (alt)
            {
                _shapeDraft.X = (float)(x0 - dx);
                _shapeDraft.Y = (float)(y0 - dy);
                _shapeDraft.Width = (float)(dx * 2.0);
                _shapeDraft.Height = (float)(dy * 2.0);
            }
            else
            {
                _shapeDraft.X = (float)x0;
                _shapeDraft.Y = (float)y0;
                _shapeDraft.Width = (float)dx;
                _shapeDraft.Height = (float)dy;
            }
            _shapeDraft.Rotation = 0f;
            double lineLen = Math.Sqrt(_shapeDraft.Width * _shapeDraft.Width + _shapeDraft.Height * _shapeDraft.Height);
            double deg = Math.Atan2(_shapeDraft.Height, _shapeDraft.Width) * 180.0 / Math.PI;
            ShowTransientHud($"L: {(int)Math.Round(lineLen)} px  {(int)Math.Round(deg)}°", view);
        }
        else
        {
            double dx = doc.X - _shapeCreateAnchorDoc.X;
            double dy = doc.Y - _shapeCreateAnchorDoc.Y;
            if (shift)
            {
                double side = Math.Max(Math.Abs(dx), Math.Abs(dy));
                dx = dx >= 0 ? side : -side;
                dy = dy >= 0 ? side : -side;
            }
            if (alt)
            {
                _shapeDraft.X = (float)(_shapeCreateAnchorDoc.X - Math.Abs(dx));
                _shapeDraft.Y = (float)(_shapeCreateAnchorDoc.Y - Math.Abs(dy));
                _shapeDraft.Width = (float)(Math.Abs(dx) * 2.0);
                _shapeDraft.Height = (float)(Math.Abs(dy) * 2.0);
            }
            else
            {
                _shapeDraft.X = (float)Math.Min(_shapeCreateAnchorDoc.X, _shapeCreateAnchorDoc.X + dx);
                _shapeDraft.Y = (float)Math.Min(_shapeCreateAnchorDoc.Y, _shapeCreateAnchorDoc.Y + dy);
                _shapeDraft.Width = (float)Math.Abs(dx);
                _shapeDraft.Height = (float)Math.Abs(dy);
            }
            _shapeDraft.Rotation = 0f;
            ShowTransientHud($"W: {(int)Math.Round(_shapeDraft.Width)} px  H: {(int)Math.Round(_shapeDraft.Height)} px", view);
        }

        PushShapePreviewToEngine();
        RefreshShapeOverlay();
    }

    private void FinishShapeCreateGesture(Point doc, CanvasPointerEvent e)
    {
        HideTransientHud();
        if (_viewModel == null || _shapeDraft == null)
        {
            _shapeDraft = null;
            return;
        }

        if (!_shapeCreateDragged)
        {
            // Single click opens PS-style "Create Shape" exact dimensions dialog.
            _shapeDraft = null;
            _viewModel.SetHasActiveShapeDraft(false);
            e.Release();
            _ = ShowCreateShapeDialogAsync(doc);
            return;
        }

        if (_viewModel.ShapeMode == InkShapeMode.Selection)
        {
            CommitShapeDraft();
        }
        else
        {
            // Stay in live shape edit mode (PS Live Shapes).
            PushShapePreviewToEngine();
            RefreshShapeOverlay();
        }
    }

    private void UpdateShapeEditGesture(Point view, Point doc, bool shift, bool alt)
    {
        if (_viewModel == null || _shapeDraft == null || _shapeEditBackup == null) return;
        var b = _shapeEditBackup;
        double cx = b.X + b.Width * 0.5;
        double cy = b.Y + b.Height * 0.5;

        switch (_shapeEditHandle)
        {
            case ShapeEditHandle.Move:
            {
                float dx = (float)(doc.X - _shapeEditPressDoc.X);
                float dy = (float)(doc.Y - _shapeEditPressDoc.Y);
                if (shift)
                {
                    if (Math.Abs(dx) >= Math.Abs(dy)) dy = 0f;
                    else dx = 0f;
                }
                _shapeDraft.X = b.X + dx;
                _shapeDraft.Y = b.Y + dy;
                ShowTransientHud($"ΔX: {(int)Math.Round(dx)}  ΔY: {(int)Math.Round(dy)}", view);
                break;
            }
            case ShapeEditHandle.Rotate:
            {
                double ang = Math.Atan2(doc.Y - cy, doc.X - cx);
                double next = b.Rotation + (ang - _shapeEditStartAngle);
                if (shift) next = Math.Round(next / (Math.PI / 12.0)) * (Math.PI / 12.0);
                _shapeDraft.Rotation = (float)next;
                ShowTransientHud($"{(int)Math.Round(next * 180.0 / Math.PI)}°", view);
                break;
            }
            case ShapeEditHandle.Corner:
            {
                var (lx, ly) = ToShapeLocal(doc, cx, cy, b.Rotation);
                double hx = Math.Abs(b.Width) * 0.5;
                double hy = Math.Abs(b.Height) * 0.5;
                double distFromCorner = Math.Min(hx - Math.Abs(lx), hy - Math.Abs(ly));
                float r = (float)Math.Clamp(distFromCorner, 0.0, Math.Min(hx, hy));
                _viewModel.SetShapeCornerRadius(r, notifyState: false);
                ShowTransientHud($"圆角 {(int)Math.Round(r)} px", view);
                break;
            }
            case ShapeEditHandle.LineStart:
            {
                var (_, endPt) = GetRotatedLineEndpoints(b);
                Point startPt = doc;
                if (shift) startPt = SnapLineAngle(endPt, startPt);
                _shapeDraft.X = (float)startPt.X;
                _shapeDraft.Y = (float)startPt.Y;
                _shapeDraft.Width = (float)(endPt.X - startPt.X);
                _shapeDraft.Height = (float)(endPt.Y - startPt.Y);
                _shapeDraft.Rotation = 0f;
                double len = double.Hypot(_shapeDraft.Width, _shapeDraft.Height);
                ShowTransientHud($"L: {(int)Math.Round(len)} px", view);
                break;
            }
            case ShapeEditHandle.LineEnd:
            {
                var (startPt, _) = GetRotatedLineEndpoints(b);
                Point endPt = doc;
                if (shift) endPt = SnapLineAngle(startPt, endPt);
                _shapeDraft.X = (float)startPt.X;
                _shapeDraft.Y = (float)startPt.Y;
                _shapeDraft.Width = (float)(endPt.X - startPt.X);
                _shapeDraft.Height = (float)(endPt.Y - startPt.Y);
                _shapeDraft.Rotation = 0f;
                double len = double.Hypot(_shapeDraft.Width, _shapeDraft.Height);
                ShowTransientHud($"L: {(int)Math.Round(len)} px", view);
                break;
            }
            default:
            {
                // 8-handle scale in shape's local rotated frame
                int idx = _shapeEditHandle - ShapeEditHandle.Scale0;
                var (lx, ly) = ToShapeLocal(doc, cx, cy, b.Rotation);
                double hx0 = b.Width * 0.5;
                double hy0 = b.Height * 0.5;
                double minX = -hx0, maxX = hx0, minY = -hy0, maxY = hy0;

                bool movesLeft = idx is 0 or 7 or 6;
                bool movesRight = idx is 2 or 3 or 4;
                bool movesTop = idx is 0 or 1 or 2;
                bool movesBottom = idx is 6 or 5 or 4;

                if (alt)
                {
                    if (movesLeft || movesRight)
                    {
                        double nhx = Math.Max(1.0, Math.Abs(lx));
                        minX = -nhx; maxX = nhx;
                    }
                    if (movesTop || movesBottom)
                    {
                        double nhy = Math.Max(1.0, Math.Abs(ly));
                        minY = -nhy; maxY = nhy;
                    }
                }
                else
                {
                    if (movesLeft) minX = Math.Min(maxX - 2.0, lx);
                    if (movesRight) maxX = Math.Max(minX + 2.0, lx);
                    if (movesTop) minY = Math.Min(maxY - 2.0, ly);
                    if (movesBottom) maxY = Math.Max(minY + 2.0, ly);
                }

                double nw = maxX - minX;
                double nh = maxY - minY;
                if (shift && (movesLeft || movesRight) && (movesTop || movesBottom) && b.Width > 0 && b.Height > 0)
                {
                    double aspect = b.Width / b.Height;
                    if (nw / Math.Max(1e-4, nh) > aspect) nh = nw / aspect;
                    else nw = nh * aspect;
                    if (alt)
                    {
                        minX = -nw * 0.5; maxX = nw * 0.5;
                        minY = -nh * 0.5; maxY = nh * 0.5;
                    }
                    else
                    {
                        if (movesLeft) minX = maxX - nw; else maxX = minX + nw;
                        if (movesTop) minY = maxY - nh; else maxY = minY + nh;
                    }
                }

                double localMidX = (minX + maxX) * 0.5;
                double localMidY = (minY + maxY) * 0.5;
                double c = Math.Cos(b.Rotation), s = Math.Sin(b.Rotation);
                double newCx = cx + localMidX * c - localMidY * s;
                double newCy = cy + localMidX * s + localMidY * c;

                _shapeDraft.X = (float)(newCx - nw * 0.5);
                _shapeDraft.Y = (float)(newCy - nh * 0.5);
                _shapeDraft.Width = (float)nw;
                _shapeDraft.Height = (float)nh;
                ShowTransientHud($"W: {(int)Math.Round(nw)} px  H: {(int)Math.Round(nh)} px", view);
                break;
            }
        }

        PushShapePreviewToEngine();
        RefreshShapeOverlay();
    }

    private void FinishShapeEditGesture()
    {
        HideTransientHud();
        _shapeEditHandle = ShapeEditHandle.None;
        _shapeEditBackup = null;
        if (_viewModel != null) _viewModel.SyncFromEngine();
        RefreshShapeOverlay();
    }

    private void CancelShapeEditInProgress()
    {
        HideTransientHud();
        if (_shapeEditBackup != null)
        {
            _shapeDraft = _shapeEditBackup;
            _shapeEditBackup = null;
            PushShapePreviewToEngine();
            RefreshShapeOverlay();
        }
        _shapeEditHandle = ShapeEditHandle.None;
    }

    public void CommitShapeDraft()
    {
        if (_viewModel == null || _shapeDraft == null) return;
        var p = _viewModel.BuildShapeParams(_shapeDraft.X, _shapeDraft.Y, _shapeDraft.Width, _shapeDraft.Height, _shapeDraft.Rotation);
        _shapeDraft = null;
        _shapeEditBackup = null;
        _shapeEditHandle = ShapeEditHandle.None;
        _overlay.ClearShapeOverlay();
        _viewModel.SetHasActiveShapeDraft(false);

        if (_viewModel.ShapeMode == InkShapeMode.Selection)
        {
            _viewModel.Session.ApplyShapeSelection(in p, _shapeSelectionOp);
        }
        else
        {
            _viewModel.Session.CommitShape(in p, out _);
        }
        _viewModel.SyncFromEngine();
        RequestFrame();
    }

    public void CancelShapeDraft()
    {
        if (_shapeDraft == null) return;
        _shapeDraft = null;
        _shapeEditBackup = null;
        _shapeEditHandle = ShapeEditHandle.None;
        _overlay.ClearShapeOverlay();
        _viewModel?.Session.CancelShapePreview();
        _viewModel?.SetHasActiveShapeDraft(false);
        HideTransientHud();
        RequestFrame();
    }

    private bool HandleShapeArrowNudge(VirtualKey key, bool shift)
    {
        if (_viewModel == null || _viewModel.ActiveTool != InkTool.Shape || _shapeDraft == null)
            return false;
        float step = shift ? 10f : 1f;
        switch (key)
        {
            case VirtualKey.Left: _shapeDraft.X -= step; break;
            case VirtualKey.Right: _shapeDraft.X += step; break;
            case VirtualKey.Up: _shapeDraft.Y -= step; break;
            case VirtualKey.Down: _shapeDraft.Y += step; break;
            default: return false;
        }
        PushShapePreviewToEngine();
        RefreshShapeOverlay();
        return true;
    }

    private void PushShapePreviewToEngine()
    {
        if (_viewModel == null || _shapeDraft == null) return;
        if (_viewModel.ShapeMode == InkShapeMode.Selection) return;
        var p = _viewModel.BuildShapeParams(_shapeDraft.X, _shapeDraft.Y, _shapeDraft.Width, _shapeDraft.Height, _shapeDraft.Rotation);
        _viewModel.Session.PreviewShape(in p);
        RequestFrame();
    }

    private void RefreshShapeOverlay()
    {
        if (_viewModel == null || _shapeDraft == null)
        {
            _overlay.ClearShapeOverlay();
            return;
        }

        var d = _shapeDraft;
        bool isLine = _viewModel.ActiveShapeKind == InkShapeKind.Line;
        bool isSel = _viewModel.ShapeMode == InkShapeMode.Selection;

        if (isLine)
        {
            var (p0, p1) = GetRotatedLineEndpoints(d);
            Point v0 = DocToView(p0);
            Point v1 = DocToView(p1);
            _overlay.UpdateShapeOverlay([v0, v1], outlineClosed: false, null, null, [v0, v1], dashedOutline: isSel);
            return;
        }

        var outlinePts = BuildShapeOutlineViewPoints(d);
        var handles9 = ComputeShapeHandles9(d);
        Point[]? corners4 = null;
        if (_viewModel.ActiveShapeKind is InkShapeKind.Rectangle or InkShapeKind.RoundedRectangle)
        {
            double viewW = Math.Abs(d.Width) * _zoom;
            double viewH = Math.Abs(d.Height) * _zoom;
            if (viewW >= 72.0 && viewH >= 72.0)
            {
                corners4 = ComputeShapeCornerHandles4(d, _viewModel.ShapeCornerRadius);
            }
        }
        _overlay.UpdateShapeOverlay(outlinePts, outlineClosed: true, handles9, corners4, null, dashedOutline: isSel);
    }

    private ShapeEditHandle HitTestShapeHandle(Point view, Point doc)
    {
        if (_viewModel == null || _shapeDraft == null) return ShapeEditHandle.None;
        var d = _shapeDraft;

        if (_viewModel.ActiveShapeKind == InkShapeKind.Line)
        {
            var (p0, p1) = GetRotatedLineEndpoints(d);
            Point v0 = DocToView(p0);
            Point v1 = DocToView(p1);
            if (double.Hypot(view.X - v0.X, view.Y - v0.Y) <= 13.0) return ShapeEditHandle.LineStart;
            if (double.Hypot(view.X - v1.X, view.Y - v1.Y) <= 13.0) return ShapeEditHandle.LineEnd;
            if (DistancePointToSegment(view, v0, v1) <= Math.Max(10.0, _viewModel.ShapeStrokeWidth * _zoom * 0.5 + 4.0))
                return ShapeEditHandle.Move;
            return ShapeEditHandle.None;
        }

        if (_viewModel.ActiveShapeKind is InkShapeKind.Rectangle or InkShapeKind.RoundedRectangle)
        {
            double viewW = Math.Abs(d.Width) * _zoom;
            double viewH = Math.Abs(d.Height) * _zoom;
            if (viewW >= 72.0 && viewH >= 72.0)
            {
                var c4 = ComputeShapeCornerHandles4(d, _viewModel.ShapeCornerRadius);
                foreach (var ch in c4)
                {
                    if (double.Hypot(view.X - ch.X, view.Y - ch.Y) <= 11.0)
                        return ShapeEditHandle.Corner;
                }
            }
        }

        var h9 = ComputeShapeHandles9(d);
        if (double.Hypot(view.X - h9[8].X, view.Y - h9[8].Y) <= 13.0) return ShapeEditHandle.Rotate;
        for (int i = 0; i < 8; i++)
        {
            if (double.Hypot(view.X - h9[i].X, view.Y - h9[i].Y) <= 11.0)
                return ShapeEditHandle.Scale0 + i;
        }

        double cx = d.X + d.Width * 0.5;
        double cy = d.Y + d.Height * 0.5;
        var (lx, ly) = ToShapeLocal(doc, cx, cy, d.Rotation);
        if (Math.Abs(lx) <= Math.Abs(d.Width) * 0.5 && Math.Abs(ly) <= Math.Abs(d.Height) * 0.5)
            return ShapeEditHandle.Move;

        return ShapeEditHandle.None;
    }

    private Point[] ComputeShapeHandles9(ShapeDraftState d)
    {
        double cx = d.X + d.Width * 0.5;
        double cy = d.Y + d.Height * 0.5;
        double hx = d.Width * 0.5;
        double hy = d.Height * 0.5;
        double c = Math.Cos(d.Rotation), s = Math.Sin(d.Rotation);
        Point Map(double lx, double ly) => DocToView(new Point(cx + lx * c - ly * s, cy + lx * s + ly * c));

        Point[] h =
        [
            Map(-hx, -hy), Map(0, -hy), Map(hx, -hy), Map(hx, 0),
            Map(hx, hy), Map(0, hy), Map(-hx, hy), Map(-hx, 0),
            default,
        ];
        double vx = h[1].X - h[5].X;
        double vy = h[1].Y - h[5].Y;
        double len = double.Hypot(vx, vy);
        h[8] = len > 1e-4
            ? new Point(h[1].X + vx / len * 24.0, h[1].Y + vy / len * 24.0)
            : new Point(h[1].X, h[1].Y - 24.0);
        return h;
    }

    private Point[] ComputeShapeCornerHandles4(ShapeDraftState d, float radius)
    {
        double cx = d.X + d.Width * 0.5;
        double cy = d.Y + d.Height * 0.5;
        double hx = Math.Abs(d.Width) * 0.5;
        double hy = Math.Abs(d.Height) * 0.5;
        double insetDoc = Math.Clamp(Math.Max(radius, 18.0 / Math.Max(0.1, _zoom)), 12.0 / Math.Max(0.1, _zoom), Math.Min(hx, hy) * 0.72);
        double c = Math.Cos(d.Rotation), s = Math.Sin(d.Rotation);
        Point Map(double lx, double ly) => DocToView(new Point(cx + lx * c - ly * s, cy + lx * s + ly * c));
        return
        [
            Map(-hx + insetDoc, -hy + insetDoc),
            Map(hx - insetDoc, -hy + insetDoc),
            Map(hx - insetDoc, hy - insetDoc),
            Map(-hx + insetDoc, hy - insetDoc),
        ];
    }

    private List<Point> BuildShapeOutlineViewPoints(ShapeDraftState d)
    {
        var pts = new List<Point>(48);
        if (_viewModel == null) return pts;
        double cx = d.X + d.Width * 0.5;
        double cy = d.Y + d.Height * 0.5;
        double hx = Math.Abs(d.Width) * 0.5;
        double hy = Math.Abs(d.Height) * 0.5;
        double c = Math.Cos(d.Rotation), s = Math.Sin(d.Rotation);
        Point Map(double lx, double ly) => DocToView(new Point(cx + lx * c - ly * s, cy + lx * s + ly * c));

        switch (_viewModel.ActiveShapeKind)
        {
            case InkShapeKind.Rectangle:
            case InkShapeKind.RoundedRectangle:
            {
                double r = Math.Clamp(_viewModel.ShapeCornerRadius, 0.0, Math.Min(hx, hy));
                if (r < 0.5)
                {
                    pts.Add(Map(-hx, -hy));
                    pts.Add(Map(hx, -hy));
                    pts.Add(Map(hx, hy));
                    pts.Add(Map(-hx, hy));
                }
                else
                {
                    (double Cx, double Cy, double Start)[] arcs =
                    [
                        (hx - r, -hy + r, -Math.PI * 0.5),
                        (hx - r, hy - r, 0.0),
                        (-hx + r, hy - r, Math.PI * 0.5),
                        (-hx + r, -hy + r, Math.PI),
                    ];
                    foreach (var (ax, ay, a0) in arcs)
                    {
                        for (int i = 0; i <= 5; i++)
                        {
                            double a = a0 + i / 5.0 * (Math.PI * 0.5);
                            pts.Add(Map(ax + r * Math.Cos(a), ay + r * Math.Sin(a)));
                        }
                    }
                }
                break;
            }
            case InkShapeKind.Ellipse:
            {
                for (int i = 0; i < 48; i++)
                {
                    double a = i / 48.0 * Math.Tau;
                    pts.Add(Map(hx * Math.Cos(a), hy * Math.Sin(a)));
                }
                break;
            }
            case InkShapeKind.Triangle:
                pts.Add(Map(0, -hy));
                pts.Add(Map(hx, hy));
                pts.Add(Map(-hx, hy));
                break;
            case InkShapeKind.Polygon:
            {
                int n = Math.Clamp(_viewModel.ShapePolygonSides, 3, 64);
                float sr = Math.Clamp(_viewModel.ShapeStarRatio, 0.1f, 1.0f);
                bool star = sr < 0.999f;
                int count = star ? n * 2 : n;
                var raw = new List<(double X, double Y)>(count);
                double minX = double.PositiveInfinity, maxX = double.NegativeInfinity;
                double minY = double.PositiveInfinity, maxY = double.NegativeInfinity;
                for (int i = 0; i < count; i++)
                {
                    double a = -Math.PI * 0.5 + i / (double)count * Math.Tau;
                    double r = (star && i % 2 == 1) ? sr : 1.0;
                    double x = r * Math.Cos(a), y = r * Math.Sin(a);
                    minX = Math.Min(minX, x); maxX = Math.Max(maxX, x);
                    minY = Math.Min(minY, y); maxY = Math.Max(maxY, y);
                    raw.Add((x, y));
                }
                double rcx = (minX + maxX) * 0.5, rcy = (minY + maxY) * 0.5;
                double rx = Math.Max(1e-5, (maxX - minX) * 0.5);
                double ry = Math.Max(1e-5, (maxY - minY) * 0.5);
                foreach (var (x, y) in raw)
                    pts.Add(Map((x - rcx) / rx * hx, (y - rcy) / ry * hy));
                break;
            }
        }
        return pts;
    }

    private async Task ShowCreateShapeDialogAsync(Point docPos)
    {
        if (_viewModel == null || XamlRoot == null || _shapeDialogOpen) return;
        _shapeDialogOpen = true;
        try
        {
            var kind = _viewModel.ActiveShapeKind;
            var stack = new StackPanel { Spacing = 10, MinWidth = 240 };

            var widthBox = new NumberBox { Header = kind == InkShapeKind.Line ? "长度 (px)" : "宽度 (px)", Value = 240, Minimum = 1, Maximum = 8192, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline };
            var heightBox = new NumberBox { Header = kind == InkShapeKind.Line ? "角度 (°)" : "高度 (px)", Value = kind == InkShapeKind.Line ? 0 : 180, Minimum = kind == InkShapeKind.Line ? -360 : 1, Maximum = kind == InkShapeKind.Line ? 360 : 8192, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline };
            stack.Children.Add(widthBox);
            stack.Children.Add(heightBox);

            NumberBox? extraBox = null;
            if (kind is InkShapeKind.Rectangle or InkShapeKind.RoundedRectangle)
            {
                extraBox = new NumberBox { Header = "圆角半径 (px)", Value = _viewModel.ShapeCornerRadius, Minimum = 0, Maximum = 500, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline };
                stack.Children.Add(extraBox);
            }
            else if (kind == InkShapeKind.Polygon)
            {
                extraBox = new NumberBox { Header = "边数", Value = _viewModel.ShapePolygonSides, Minimum = 3, Maximum = 64, SpinButtonPlacementMode = NumberBoxSpinButtonPlacementMode.Inline };
                stack.Children.Add(extraBox);
            }

            var fromCenter = new CheckBox { Content = "从点击位置居中创建", IsChecked = true };
            stack.Children.Add(fromCenter);

            var dialog = new ContentDialog
            {
                Title = $"创建{_viewModel.ActiveShapeKind.Title()}",
                Content = stack,
                PrimaryButtonText = "确定",
                CloseButtonText = "取消",
                DefaultButton = ContentDialogButton.Primary,
                XamlRoot = XamlRoot,
            };

            if (await dialog.ShowAsync() != ContentDialogResult.Primary) return;

            float w = (float)Math.Max(1.0, widthBox.Value);
            float h = (float)heightBox.Value;
            if (extraBox != null)
            {
                if (kind == InkShapeKind.Polygon) _viewModel.SetShapePolygonSides((int)Math.Round(extraBox.Value));
                else _viewModel.SetShapeCornerRadius((float)Math.Max(0.0, extraBox.Value));
            }

            if (kind == InkShapeKind.Line)
            {
                double rad = h * Math.PI / 180.0;
                float dx = (float)(w * Math.Cos(rad));
                float dy = (float)(w * Math.Sin(rad));
                _shapeDraft = new ShapeDraftState
                {
                    X = fromCenter.IsChecked == true ? (float)(docPos.X - dx * 0.5) : (float)docPos.X,
                    Y = fromCenter.IsChecked == true ? (float)(docPos.Y - dy * 0.5) : (float)docPos.Y,
                    Width = dx,
                    Height = dy,
                };
            }
            else
            {
                float hh = Math.Max(1f, h);
                _shapeDraft = new ShapeDraftState
                {
                    X = fromCenter.IsChecked == true ? (float)(docPos.X - w * 0.5) : (float)docPos.X,
                    Y = fromCenter.IsChecked == true ? (float)(docPos.Y - hh * 0.5) : (float)docPos.Y,
                    Width = w,
                    Height = hh,
                };
            }

            _viewModel.SetHasActiveShapeDraft(true);
            if (_viewModel.ShapeMode == InkShapeMode.Selection)
            {
                CommitShapeDraft();
            }
            else
            {
                PushShapePreviewToEngine();
                RefreshShapeOverlay();
            }
        }
        finally
        {
            _shapeDialogOpen = false;
        }
    }

    private static (Point Start, Point End) GetRotatedLineEndpoints(ShapeDraftState d)
    {
        double cx = d.X + d.Width * 0.5;
        double cy = d.Y + d.Height * 0.5;
        double hx = d.Width * 0.5;
        double hy = d.Height * 0.5;
        double c = Math.Cos(d.Rotation), s = Math.Sin(d.Rotation);
        double rx = hx * c - hy * s;
        double ry = hx * s + hy * c;
        return (new Point(cx - rx, cy - ry), new Point(cx + rx, cy + ry));
    }

    private static (double X, double Y) ToShapeLocal(Point doc, double cx, double cy, double rotation)
    {
        double dx = doc.X - cx;
        double dy = doc.Y - cy;
        double c = Math.Cos(rotation), s = Math.Sin(rotation);
        return (dx * c + dy * s, -dx * s + dy * c);
    }

    private static Point SnapLineAngle(Point origin, Point target)
    {
        double dx = target.X - origin.X;
        double dy = target.Y - origin.Y;
        double len = double.Hypot(dx, dy);
        double ang = Math.Round(Math.Atan2(dy, dx) / (Math.PI / 4.0)) * (Math.PI / 4.0);
        return new Point(origin.X + len * Math.Cos(ang), origin.Y + len * Math.Sin(ang));
    }

    private static double DistancePointToSegment(Point p, Point a, Point b)
    {
        double ex = b.X - a.X, ey = b.Y - a.Y;
        double denom = ex * ex + ey * ey;
        double t = denom > 1e-6 ? Math.Clamp(((p.X - a.X) * ex + (p.Y - a.Y) * ey) / denom, 0.0, 1.0) : 0.0;
        return double.Hypot(p.X - (a.X + ex * t), p.Y - (a.Y + ey * t));
    }
}
