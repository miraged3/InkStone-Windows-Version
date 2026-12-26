using System;
using InkStone.App.Native;

namespace InkStone.App.Models;

public sealed partial class StudioViewModel
{
    private InkShapeKind _activeShapeKind = InkShapeKind.Rectangle;
    private InkShapeMode _shapeMode = InkShapeMode.ShapeLayer;
    private bool _shapeFillEnabled = true;
    private bool _shapeFillFollowsForeground = true;
    private RgbColor _shapeCustomFillColor = new(0f, 0f, 0f, 1f);
    private bool _shapeStrokeEnabled;
    private RgbColor _shapeStrokeColor = new(0f, 0f, 0f, 1f);
    private float _shapeStrokeWidth = 4f;
    private InkShapeStrokeAlign _shapeStrokeAlign = InkShapeStrokeAlign.Center;
    private InkShapeDashStyle _shapeStrokeDash = InkShapeDashStyle.Solid;
    private InkShapeLineCap _shapeStrokeCap = InkShapeLineCap.Round;
    private float _shapeCornerRadius;
    private float _lastRoundedRectRadius = 24f;
    private int _shapePolygonSides = 5;
    private float _shapeStarRatio = 1.0f;
    private bool _shapeLineArrowStart;
    private bool _shapeLineArrowEnd;
    private float _shapeOpacity = 1.0f;
    private bool _shapePigmentMixing;
    private bool _hasActiveShapeDraft;

    public event Action? ShapeOptionsChanged;
    public event Action? RequestCommitShapeDraft;
    public event Action? RequestCancelShapeDraft;

    public InkShapeKind ActiveShapeKind => _activeShapeKind;
    public InkShapeMode ShapeMode => _shapeMode;
    public bool ShapeFillEnabled => _shapeFillEnabled;
    public bool ShapeFillFollowsForeground => _shapeFillFollowsForeground;
    public RgbColor ShapeFillColor => _shapeFillFollowsForeground ? ForegroundColor : _shapeCustomFillColor;
    public bool ShapeStrokeEnabled => _shapeStrokeEnabled;
    public RgbColor ShapeStrokeColor => _shapeStrokeColor;
    public float ShapeStrokeWidth => _shapeStrokeWidth;
    public InkShapeStrokeAlign ShapeStrokeAlign => _shapeStrokeAlign;
    public InkShapeDashStyle ShapeStrokeDash => _shapeStrokeDash;
    public InkShapeLineCap ShapeStrokeCap => _shapeStrokeCap;
    public float ShapeCornerRadius => _shapeCornerRadius;
    public int ShapePolygonSides => _shapePolygonSides;
    public float ShapeStarRatio => _shapeStarRatio;
    public bool ShapeLineArrowStart => _shapeLineArrowStart;
    public bool ShapeLineArrowEnd => _shapeLineArrowEnd;
    public float ShapeOpacity => _shapeOpacity;
    public bool ShapePigmentMixing => _shapePigmentMixing;
    public bool HasActiveShapeDraft => _hasActiveShapeDraft;

    internal void SetHasActiveShapeDraft(bool active)
    {
        if (_hasActiveShapeDraft == active) return;
        _hasActiveShapeDraft = active;
        StateSynced?.Invoke();
    }

    public void SelectShapeKind(InkShapeKind kind)
    {
        if (_activeShapeKind != kind)
        {
            if (_activeShapeKind == InkShapeKind.RoundedRectangle && _shapeCornerRadius > 0f)
                _lastRoundedRectRadius = _shapeCornerRadius;

            _activeShapeKind = kind;
            if (kind == InkShapeKind.RoundedRectangle && _shapeCornerRadius < 1f)
                _shapeCornerRadius = Math.Max(4f, _lastRoundedRectRadius);
            else if (kind == InkShapeKind.Rectangle)
                _shapeCornerRadius = 0f;
            else if (kind == InkShapeKind.Line && !_shapeStrokeEnabled)
                _shapeStrokeEnabled = true;

            RaiseShapeOptionsChanged();
        }
        if (ActiveTool != InkTool.Shape) SelectTool(InkTool.Shape);
        else StateSynced?.Invoke();
    }

    public void CycleShapeKind()
    {
        int next = ((int)_activeShapeKind + 1) % 6;
        SelectShapeKind((InkShapeKind)next);
        RaiseNotification($"{_activeShapeKind.Title()}工具");
    }

    public void SetShapeMode(InkShapeMode mode)
    {
        if (_shapeMode == mode) return;
        _shapeMode = mode;
        RaiseShapeOptionsChanged();
        StateSynced?.Invoke();
    }

    public void SetShapeFillEnabled(bool enabled)
    {
        if (_shapeFillEnabled == enabled) return;
        _shapeFillEnabled = enabled;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeFillFollowsForeground(bool follow)
    {
        if (_shapeFillFollowsForeground == follow) return;
        _shapeFillFollowsForeground = follow;
        if (!follow) _shapeCustomFillColor = ForegroundColor;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeCustomFillColor(RgbColor color)
    {
        _shapeFillEnabled = true;
        _shapeFillFollowsForeground = false;
        _shapeCustomFillColor = color;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeStrokeEnabled(bool enabled)
    {
        if (_shapeStrokeEnabled == enabled) return;
        _shapeStrokeEnabled = enabled;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeStrokeColor(RgbColor color)
    {
        _shapeStrokeEnabled = true;
        _shapeStrokeColor = color;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeStrokeWidth(float width)
    {
        if (!float.IsFinite(width)) return;
        float clamped = Math.Clamp(width, 0.5f, 200f);
        bool enabledNow = !_shapeStrokeEnabled && clamped > 0f;
        if (Math.Abs(_shapeStrokeWidth - clamped) < 0.01f && !enabledNow) return;
        _shapeStrokeWidth = clamped;
        if (enabledNow) _shapeStrokeEnabled = true;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeStrokeAlign(InkShapeStrokeAlign align)
    {
        if (_shapeStrokeAlign == align) return;
        _shapeStrokeAlign = align;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeStrokeDash(InkShapeDashStyle dash)
    {
        if (_shapeStrokeDash == dash) return;
        _shapeStrokeDash = dash;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeStrokeCap(InkShapeLineCap cap)
    {
        if (_shapeStrokeCap == cap) return;
        _shapeStrokeCap = cap;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeCornerRadius(float radius, bool notifyState = true)
    {
        if (!float.IsFinite(radius)) return;
        float clamped = Math.Clamp(radius, 0f, 500f);
        if (Math.Abs(_shapeCornerRadius - clamped) < 0.01f) return;
        _shapeCornerRadius = clamped;
        if (_activeShapeKind == InkShapeKind.RoundedRectangle && clamped > 0f)
            _lastRoundedRectRadius = clamped;
        if (_activeShapeKind == InkShapeKind.Rectangle && clamped > 0f)
            _shapeCornerRadius = clamped;
        ShapeOptionsChanged?.Invoke();
        if (notifyState) StateSynced?.Invoke();
    }

    public void SetShapePolygonSides(int sides)
    {
        int clamped = Math.Clamp(sides, 3, 64);
        if (_shapePolygonSides == clamped) return;
        _shapePolygonSides = clamped;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeStarRatio(float ratio)
    {
        if (!float.IsFinite(ratio)) return;
        float clamped = Math.Clamp(ratio, 0.1f, 1.0f);
        if (Math.Abs(_shapeStarRatio - clamped) < 0.001f) return;
        _shapeStarRatio = clamped;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeLineArrowStart(bool enabled)
    {
        if (_shapeLineArrowStart == enabled) return;
        _shapeLineArrowStart = enabled;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeLineArrowEnd(bool enabled)
    {
        if (_shapeLineArrowEnd == enabled) return;
        _shapeLineArrowEnd = enabled;
        RaiseShapeOptionsChanged();
    }

    public void SetShapeOpacity(float opacity)
    {
        if (!float.IsFinite(opacity)) return;
        float clamped = Math.Clamp(opacity, 0.01f, 1.0f);
        if (Math.Abs(_shapeOpacity - clamped) < 0.001f) return;
        _shapeOpacity = clamped;
        RaiseShapeOptionsChanged();
    }

    public void SetShapePigmentMixing(bool enabled)
    {
        if (_shapePigmentMixing == enabled) return;
        _shapePigmentMixing = enabled;
        RaiseShapeOptionsChanged();
    }

    public void CommitActiveShapeDraft() => RequestCommitShapeDraft?.Invoke();
    public void CancelActiveShapeDraft() => RequestCancelShapeDraft?.Invoke();

    public InkShapeParams BuildShapeParams(float x, float y, float width, float height, float rotation)
    {
        var fill = ShapeFillColor;
        var stroke = _shapeStrokeColor;
        return new InkShapeParams
        {
            Kind = _activeShapeKind,
            Mode = _shapeMode,
            X = x,
            Y = y,
            Width = width,
            Height = height,
            Rotation = rotation,
            CornerRadius = _shapeCornerRadius,
            PolygonSides = _shapePolygonSides,
            StarRatio = _shapeStarRatio,
            FillColor = new InkColor(fill.R, fill.G, fill.B, 1f),
            StrokeColor = new InkColor(stroke.R, stroke.G, stroke.B, 1f),
            StrokeWidth = _shapeStrokeWidth,
            StrokeAlign = _shapeStrokeAlign,
            StrokeDash = _shapeStrokeDash,
            StrokeCap = _shapeStrokeCap,
            Opacity = _shapeOpacity,
            FillEnabled = _shapeFillEnabled ? (byte)1 : (byte)0,
            StrokeEnabled = (_shapeStrokeEnabled || _activeShapeKind == InkShapeKind.Line) ? (byte)1 : (byte)0,
            Pigment = _shapePigmentMixing ? (byte)1 : (byte)0,
            ArrowStart = _shapeLineArrowStart ? (byte)1 : (byte)0,
            ArrowEnd = _shapeLineArrowEnd ? (byte)1 : (byte)0,
        };
    }

    private void RaiseShapeOptionsChanged()
    {
        ShapeOptionsChanged?.Invoke();
    }

    private void NotifyForegroundChangedForShape()
    {
        if (_hasActiveShapeDraft && _shapeFillFollowsForeground)
        {
            ShapeOptionsChanged?.Invoke();
        }
    }
}
